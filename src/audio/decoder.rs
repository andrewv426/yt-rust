use rusty_opus::OpusDecoder;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_OPUS, Decoder, DecoderOptions};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::{Time, TimeBase};

use super::AudioCodec;
use super::stream::BufferedHttpStream;

const OPUS_RATE: u32 = 48_000;
// 120 ms at 48 kHz, the longest opus packet
const OPUS_MAX_FRAME: usize = 5_760;

enum Codec {
    Opus {
        decoder: OpusDecoder,
        pcm: Vec<f32>,
        skip_frames: usize,
    },
    Symphonia {
        decoder: Box<dyn Decoder>,
        buf: Option<SampleBuffer<f32>>,
    },
}

/// demuxes webm/opus or mp4/aac and yields interleaved f32 pcm
pub struct TrackDecoder {
    format: Box<dyn FormatReader>,
    track_id: u32,
    time_base: Option<TimeBase>,
    codec: Codec,
    sample_rate: u32,
    channels: u16,
}

impl MediaSource for BufferedHttpStream {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(BufferedHttpStream::byte_len(self))
    }
}

impl TrackDecoder {
    pub fn open(source: Box<dyn MediaSource>, codec: AudioCodec) -> Result<Self, String> {
        let mut hint = Hint::new();
        hint.with_extension(match codec {
            AudioCodec::Opus => "webm",
            AudioCodec::Aac => "m4a",
        });
        let mss = MediaSourceStream::new(source, Default::default());
        let probed = symphonia::default::get_probe()
            .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
            .map_err(|e| format!("probe container: {e}"))?;
        let format = probed.format;
        let track = format
            .default_track()
            .ok_or("container has no audio track")?;
        let params = track.codec_params.clone();
        let track_id = track.id;

        let (codec, sample_rate, channels) = if params.codec == CODEC_TYPE_OPUS {
            let head = params.extra_data.as_deref().unwrap_or(&[]);
            // OpusHead: magic(8) version(1) channels(1) pre_skip(2 le)
            let channels = head
                .get(9)
                .copied()
                .map(u16::from)
                .or_else(|| params.channels.map(|c| c.count() as u16))
                .unwrap_or(2)
                .clamp(1, 2);
            let pre_skip = head
                .get(10..12)
                .map(|b| u16::from_le_bytes([b[0], b[1]]) as usize)
                .unwrap_or(0);
            let decoder = OpusDecoder::new(OPUS_RATE as i32, channels as usize)
                .map_err(|e| format!("create opus decoder: {e:?}"))?;
            (
                Codec::Opus {
                    decoder,
                    pcm: vec![0.0; OPUS_MAX_FRAME * channels as usize],
                    skip_frames: pre_skip,
                },
                OPUS_RATE,
                channels,
            )
        } else {
            let decoder = symphonia::default::get_codecs()
                .make(&params, &DecoderOptions::default())
                .map_err(|e| format!("create decoder: {e}"))?;
            let rate = params.sample_rate.ok_or("track has no sample rate")?;
            let channels = params.channels.map(|c| c.count() as u16).unwrap_or(2);
            (Codec::Symphonia { decoder, buf: None }, rate, channels)
        };

        Ok(Self {
            format,
            track_id,
            time_base: params.time_base,
            codec,
            sample_rate,
            channels,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// next chunk of interleaved samples; `Ok(None)` at end of stream
    pub fn next_chunk(&mut self) -> Result<Option<&[f32]>, String> {
        let Some((start, end)) = self.decode_next()? else {
            return Ok(None);
        };
        Ok(Some(match &self.codec {
            Codec::Opus { pcm, .. } => &pcm[start..end],
            Codec::Symphonia { buf, .. } => &buf.as_ref().expect("filled by decode_next").samples()[start..end],
        }))
    }

    // decodes one packet into the codec's own buffer and returns the filled sample range
    fn decode_next(&mut self) -> Result<Option<(usize, usize)>, String> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(p) => p,
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    return Ok(None);
                }
                Err(SymError::ResetRequired) => return Ok(None),
                Err(e) => return Err(format!("read packet: {e}")),
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            match &mut self.codec {
                Codec::Opus {
                    decoder,
                    pcm,
                    skip_frames,
                } => {
                    let ch = self.channels as usize;
                    let frames = match decoder.decode(&packet.data, OPUS_MAX_FRAME, pcm) {
                        Ok(n) => n,
                        // one corrupt packet shouldn't kill the song
                        Err(_) => continue,
                    };
                    let skip = (*skip_frames).min(frames);
                    *skip_frames -= skip;
                    if skip == frames {
                        continue;
                    }
                    return Ok(Some((skip * ch, frames * ch)));
                }
                Codec::Symphonia { decoder, buf } => {
                    let decoded = match decoder.decode(&packet) {
                        Ok(d) => d,
                        Err(SymError::DecodeError(_)) => continue,
                        Err(e) => return Err(format!("decode: {e}")),
                    };
                    let spec = *decoded.spec();
                    let needed = decoded.capacity() * spec.channels.count();
                    if buf.as_ref().is_none_or(|b| b.capacity() < needed) {
                        *buf = Some(SampleBuffer::new(decoded.capacity() as u64, spec));
                    }
                    let sb = buf.as_mut().expect("allocated above");
                    sb.copy_interleaved_ref(decoded);
                    let n = sb.samples().len();
                    if n == 0 {
                        continue;
                    }
                    return Ok(Some((0, n)));
                }
            }
        }
    }

    /// seeks to roughly `secs` and returns where decoding actually resumes
    pub fn seek(&mut self, secs: f64) -> Result<f64, String> {
        let time = Time::new(secs.max(0.0).trunc() as u64, secs.max(0.0).fract());
        let seeked = self
            .format
            .seek(
                SeekMode::Coarse,
                SeekTo::Time {
                    time,
                    track_id: Some(self.track_id),
                },
            )
            .map_err(|e| format!("seek: {e}"))?;
        match &mut self.codec {
            Codec::Opus {
                decoder,
                skip_frames,
                ..
            } => {
                *decoder = OpusDecoder::new(OPUS_RATE as i32, self.channels as usize)
                    .map_err(|e| format!("reset opus decoder: {e:?}"))?;
                *skip_frames = 0;
            }
            Codec::Symphonia { decoder, .. } => decoder.reset(),
        }
        Ok(match self.time_base {
            Some(tb) => {
                let t = tb.calc_time(seeked.actual_ts);
                t.seconds as f64 + t.frac
            }
            None => secs,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // decodes real youtube downloads; point YTRUST_AUDIO_FIXTURES at a dir holding
    // 251.webm and 140.m4a and run `cargo test -- --ignored live_`
    #[test]
    #[ignore]
    fn live_decodes_and_seeks_real_streams() {
        let dir = std::path::PathBuf::from(std::env::var("YTRUST_AUDIO_FIXTURES").unwrap());
        for (file, codec, rate) in [("251.webm", AudioCodec::Opus, 48_000), ("140.m4a", AudioCodec::Aac, 44_100)] {
            let data = std::fs::read(dir.join(file)).unwrap();
            let stream = BufferedHttpStream::from_bytes(data);
            let mut dec = TrackDecoder::open(Box::new(stream), codec).unwrap();
            assert_eq!(dec.sample_rate(), rate, "{file}");
            assert_eq!(dec.channels(), 2, "{file}");

            let mut total = 0usize;
            let mut peak = 0f32;
            while let Some(chunk) = dec.next_chunk().unwrap() {
                total += chunk.len();
                peak = chunk.iter().fold(peak, |m, s| m.max(s.abs()));
            }
            let secs = total as f64 / 2.0 / rate as f64;
            assert!((secs - 213.0).abs() < 2.0, "{file} decoded {secs}s");
            assert!(peak > 0.1 && peak <= 1.5, "{file} peak {peak}");

            let landed = dec.seek(120.0).unwrap();
            assert!((landed - 120.0).abs() < 5.0, "{file} seek landed at {landed}");
            assert!(dec.next_chunk().unwrap().is_some_and(|c| !c.is_empty()));
        }
    }
}
