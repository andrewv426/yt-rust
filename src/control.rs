//! A local socket that lets another app on this Mac save the playing song to one of the user's
//! playlists. Notched, the notch timer, is the client. Each connection carries one JSON request
//! line and gets one JSON reply line.
//!
//! No credential crosses the socket: yt-rust makes the YouTube call with its own session. The
//! socket file is mode 0600 inside the user's Application Support folder.
//!
//! ```text
//! → {"v":1,"op":"library"}
//! ← {"ok":true,"song":{"video_id":"…","title":"…","artists":["…"]},"playlists":[{"id":"PL…","title":"…"}]}
//! → {"v":1,"op":"add","video_id":"…","playlist_id":"PL…"}
//! ← {"ok":true}
//! ← {"ok":false,"error":"quota_exceeded","message":"…"}
//! ```

use std::future::Future;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener as StdUnixListener;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

use crate::app::{AccountState, App};
use crate::model::{PlaylistId, Song, VideoId};

pub const SOCKET_FILENAME: &str = "control.sock";
pub const PROTOCOL_VERSION: u32 = 1;
const MAX_REQUEST_BYTES: u64 = 4 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Access {
    #[default]
    SignedOut,
    ReadOnly,
    Writable,
}

/// What the socket may tell a client, copied from `App` after each update. The server never
/// touches `App`, which lives on the main thread.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Snapshot {
    pub access: Access,
    pub song: Option<Song>,
    pub playlists: Vec<(PlaylistId, String)>,
}

impl Snapshot {
    pub fn of(app: &App) -> Self {
        let access = match app.account {
            AccountState::Connected { .. } if app.can_write_playlists() => Access::Writable,
            AccountState::Connected { .. } => Access::ReadOnly,
            _ => Access::SignedOut,
        };
        Self {
            access,
            song: app.now_playing().map(|entry| entry.song.clone()),
            playlists: app
                .writable_playlists()
                .into_iter()
                .map(|p| (p.id.clone(), p.title.clone()))
                .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddError {
    SignedOut,
    AuthExpired,
    QuotaExceeded,
    /// The insert was sent but YouTube never confirmed it, so it may or may not have landed.
    Unconfirmed,
    Network,
    Other(String),
}

pub type AddFuture = Pin<Box<dyn Future<Output = Result<(), AddError>> + Send>>;
pub type AddFn = Arc<dyn Fn(PlaylistId, VideoId) -> AddFuture + Send + Sync>;

#[derive(Deserialize)]
struct Envelope {
    v: u32,
    #[serde(flatten)]
    request: Request,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    Library,
    Add {
        video_id: String,
        playlist_id: String,
    },
}

/// Answers one request line against `snapshot`. `add` runs only for a valid add to a playlist
/// the snapshot lists as writable.
pub async fn respond(line: &str, snapshot: &Snapshot, add: &AddFn) -> Value {
    let Ok(envelope) = serde_json::from_str::<Envelope>(line) else {
        return failure(
            "bad_request",
            "The request is not a known yt-rust control request.",
        );
    };
    if envelope.v != PROTOCOL_VERSION {
        return failure(
            "unsupported_version",
            &format!("This yt-rust speaks control protocol {PROTOCOL_VERSION}."),
        );
    }
    match snapshot.access {
        Access::SignedOut => {
            return failure("signed_out", "Connect a Google account in yt-rust.");
        }
        Access::ReadOnly => {
            return failure("read_only", "This yt-rust build cannot edit playlists.");
        }
        Access::Writable => {}
    }
    match envelope.request {
        Request::Library => {
            let Some(song) = &snapshot.song else {
                return failure("nothing_playing", "Nothing is playing in yt-rust.");
            };
            let playlists: Vec<Value> = snapshot
                .playlists
                .iter()
                .map(|(id, title)| json!({ "id": id.0, "title": title }))
                .collect();
            json!({
                "ok": true,
                "song": {
                    "video_id": song.video_id.0,
                    "title": song.title,
                    "artists": song.artists.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
                },
                "playlists": playlists,
            })
        }
        Request::Add {
            video_id,
            playlist_id,
        } => {
            if !is_video_id(&video_id) {
                return failure("bad_request", "The video id is not valid.");
            }
            let Some((playlist, _)) = snapshot
                .playlists
                .iter()
                .find(|(id, _)| id.0 == playlist_id)
            else {
                return failure("unknown_playlist", "That playlist is not one you can edit.");
            };
            match add(playlist.clone(), VideoId(video_id)).await {
                Ok(()) => json!({ "ok": true }),
                Err(err) => add_failure(err),
            }
        }
    }
}

fn add_failure(err: AddError) -> Value {
    match err {
        AddError::SignedOut => failure("signed_out", "Connect a Google account in yt-rust."),
        AddError::AuthExpired => {
            failure("auth_expired", "Reconnect your Google account in yt-rust.")
        }
        AddError::QuotaExceeded => failure(
            "quota_exceeded",
            "The YouTube API quota is used up for today.",
        ),
        AddError::Unconfirmed => failure(
            "unconfirmed",
            "YouTube did not confirm the save. Check the playlist.",
        ),
        AddError::Network => failure("network", "yt-rust could not reach YouTube."),
        AddError::Other(message) => failure("failed", &message),
    }
}

fn failure(code: &str, message: &str) -> Value {
    json!({ "ok": false, "error": code, "message": message })
}

fn is_video_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Binds the socket at `path`, replacing a file left by an instance that exited without cleaning
/// up. Fails with `AddrInUse` while another instance still answers there.
pub fn bind(path: &Path) -> io::Result<StdUnixListener> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if std::os::unix::net::UnixStream::connect(path).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            "another yt-rust is serving the control socket",
        ));
    }
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let listener = StdUnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

/// Accepts connections until the runtime shuts down. Only reading the request is bounded in time:
/// an add runs to completion, so dropping a slow reply never leaves a write half-sent.
pub async fn serve(listener: StdUnixListener, snapshot: Arc<Mutex<Snapshot>>, add: AddFn) {
    let listener = match UnixListener::from_std(listener) {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!("yt-rust control socket: {err}");
            return;
        }
    };
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let snapshot = Arc::clone(&snapshot);
                let add = Arc::clone(&add);
                tokio::spawn(async move {
                    let _ = answer(stream, &snapshot, &add).await;
                });
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

async fn answer(stream: UnixStream, snapshot: &Mutex<Snapshot>, add: &AddFn) -> io::Result<()> {
    let (read, mut write) = stream.into_split();
    let mut line = String::new();
    let read = tokio::time::timeout(
        REQUEST_TIMEOUT,
        BufReader::new(read.take(MAX_REQUEST_BYTES)).read_line(&mut line),
    )
    .await;
    let reply = match read {
        Ok(Ok(n)) if n > 0 => {
            let snapshot = snapshot
                .lock()
                .expect("control snapshot lock poisoned")
                .clone();
            respond(line.trim_end(), &snapshot, add).await
        }
        _ => failure("bad_request", "No request line arrived."),
    };
    write.write_all(format!("{reply}\n").as_bytes()).await?;
    write.shutdown().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{PlaylistPrivacy, PlaylistSummary, PlaylistsLoadState};
    use crate::model::Credit;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::AsyncBufReadExt;

    fn song() -> Song {
        Song {
            video_id: VideoId("dQw4w9WgXcQ".into()),
            title: "Can I Call You Rose?".into(),
            thumbnail_url: None,
            artists: vec![Credit::unlinked("Thee Sacred Souls")],
            album: None,
            duration_secs: Some(190),
        }
    }

    fn writable() -> Snapshot {
        Snapshot {
            access: Access::Writable,
            song: Some(song()),
            playlists: vec![
                (PlaylistId("PLchill".into()), "Chill".into()),
                (PlaylistId("PLgym".into()), "Gym".into()),
            ],
        }
    }

    type Calls = Arc<Mutex<Vec<(String, String)>>>;

    /// Records each add and answers with `result`.
    fn recorder(result: Result<(), AddError>) -> (AddFn, Calls) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&calls);
        let add: AddFn = Arc::new(move |playlist: PlaylistId, video: VideoId| {
            seen.lock().unwrap().push((playlist.0, video.0));
            let result = result.clone();
            Box::pin(async move { result })
        });
        (add, calls)
    }

    async fn ask(line: &str, snapshot: &Snapshot) -> Value {
        let (add, _) = recorder(Ok(()));
        respond(line, snapshot, &add).await
    }

    #[tokio::test]
    async fn library_lists_the_playing_song_and_writable_playlists() {
        let reply = ask(r#"{"v":1,"op":"library"}"#, &writable()).await;
        assert_eq!(
            reply,
            json!({
                "ok": true,
                "song": {"video_id": "dQw4w9WgXcQ", "title": "Can I Call You Rose?", "artists": ["Thee Sacred Souls"]},
                "playlists": [{"id": "PLchill", "title": "Chill"}, {"id": "PLgym", "title": "Gym"}],
            })
        );
    }

    #[tokio::test]
    async fn requests_name_why_they_cannot_be_answered() {
        let library = r#"{"v":1,"op":"library"}"#;
        let cases = [
            (Snapshot::default(), library, "signed_out"),
            (
                Snapshot {
                    access: Access::ReadOnly,
                    ..writable()
                },
                library,
                "read_only",
            ),
            (
                Snapshot {
                    song: None,
                    ..writable()
                },
                library,
                "nothing_playing",
            ),
            (
                writable(),
                r#"{"v":2,"op":"library"}"#,
                "unsupported_version",
            ),
            (
                writable(),
                r#"{"v":1,"op":"delete_everything"}"#,
                "bad_request",
            ),
            (writable(), "not json", "bad_request"),
        ];
        for (snapshot, line, code) in cases {
            let reply = ask(line, &snapshot).await;
            assert_eq!(reply["ok"], json!(false), "{line}");
            assert_eq!(reply["error"], json!(code), "{line}");
        }
    }

    #[tokio::test]
    async fn add_saves_the_given_video_to_a_listed_playlist() {
        let (add, calls) = recorder(Ok(()));
        let reply = respond(
            r#"{"v":1,"op":"add","video_id":"dQw4w9WgXcQ","playlist_id":"PLgym"}"#,
            &writable(),
            &add,
        )
        .await;
        assert_eq!(reply, json!({"ok": true}));
        assert_eq!(
            *calls.lock().unwrap(),
            vec![("PLgym".to_string(), "dQw4w9WgXcQ".to_string())]
        );
    }

    #[tokio::test]
    async fn add_refuses_a_playlist_or_video_it_should_not_touch() {
        let (add, calls) = recorder(Ok(()));
        let cases = [
            (
                r#"{"v":1,"op":"add","video_id":"dQw4w9WgXcQ","playlist_id":"PLsomeoneelse"}"#,
                "unknown_playlist",
            ),
            (
                r#"{"v":1,"op":"add","video_id":"../../etc","playlist_id":"PLgym"}"#,
                "bad_request",
            ),
            (
                r#"{"v":1,"op":"add","video_id":"","playlist_id":"PLgym"}"#,
                "bad_request",
            ),
        ];
        for (line, code) in cases {
            let reply = respond(line, &writable(), &add).await;
            assert_eq!(reply["error"], json!(code), "{line}");
        }
        assert!(calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn add_reports_what_went_wrong() {
        let cases = [
            (AddError::SignedOut, "signed_out"),
            (AddError::AuthExpired, "auth_expired"),
            (AddError::QuotaExceeded, "quota_exceeded"),
            (AddError::Unconfirmed, "unconfirmed"),
            (AddError::Network, "network"),
            (AddError::Other("HTTP 500".into()), "failed"),
        ];
        for (err, code) in cases {
            let (add, _) = recorder(Err(err));
            let reply = respond(
                r#"{"v":1,"op":"add","video_id":"dQw4w9WgXcQ","playlist_id":"PLchill"}"#,
                &writable(),
                &add,
            )
            .await;
            assert_eq!(reply["ok"], json!(false));
            assert_eq!(reply["error"], json!(code));
        }
    }

    #[test]
    fn snapshot_follows_the_account_and_the_queue() {
        let mut app = App::new(true);
        assert_eq!(Snapshot::of(&app), Snapshot::default());

        let summary = |id: &str, title: &str, writable: bool| PlaylistSummary {
            id: PlaylistId(id.into()),
            title: title.into(),
            privacy: PlaylistPrivacy::Private,
            thumbnail_url: None,
            item_count: None,
            writable,
        };
        app.account = AccountState::Connected {
            channel_name: None,
            playlists: PlaylistsLoadState::Loaded(vec![
                summary("PLmine", "Mine", true),
                summary("LL", "Liked videos", false),
            ]),
        };
        app.update(crate::app::Message::PlayNow(vec![song()]));
        let snapshot = Snapshot::of(&app);
        assert_eq!(snapshot.access, Access::Writable);
        assert_eq!(snapshot.song, Some(song()));
        assert_eq!(
            snapshot.playlists,
            vec![(PlaylistId("PLmine".into()), "Mine".into())]
        );

        assert_eq!(Snapshot::of(&App::new(false)).access, Access::SignedOut);
        let mut read_only = App::new(false);
        read_only.account = app.account.clone();
        assert_eq!(Snapshot::of(&read_only).access, Access::ReadOnly);
    }

    fn temp_socket(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ytr-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join(SOCKET_FILENAME)
    }

    async fn exchange(path: &Path, line: &str) -> Value {
        let mut stream = UnixStream::connect(path).await.expect("connect");
        stream
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
        let mut reply = String::new();
        BufReader::new(stream).read_line(&mut reply).await.unwrap();
        serde_json::from_str(&reply).expect("one JSON reply line")
    }

    #[tokio::test]
    async fn the_socket_answers_one_line_per_connection() {
        let path = temp_socket("serve");
        let listener = bind(&path).expect("bind");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "only this user may connect");

        let snapshot = Arc::new(Mutex::new(writable()));
        let adds = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&adds);
        let add: AddFn = Arc::new(move |_, _| {
            counted.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        });
        tokio::spawn(serve(listener, Arc::clone(&snapshot), add));

        let library = exchange(&path, r#"{"v":1,"op":"library"}"#).await;
        assert_eq!(library["song"]["video_id"], json!("dQw4w9WgXcQ"));
        let added = exchange(
            &path,
            r#"{"v":1,"op":"add","video_id":"dQw4w9WgXcQ","playlist_id":"PLchill"}"#,
        )
        .await;
        assert_eq!(added, json!({"ok": true}));
        assert_eq!(adds.load(Ordering::SeqCst), 1);

        *snapshot.lock().unwrap() = Snapshot::default();
        let signed_out = exchange(&path, r#"{"v":1,"op":"library"}"#).await;
        assert_eq!(
            signed_out["error"],
            json!("signed_out"),
            "the server reads the latest snapshot"
        );

        let second = bind(&path).expect_err("a live socket is not taken over");
        assert_eq!(second.kind(), io::ErrorKind::AddrInUse);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn bind_replaces_a_socket_left_by_a_crashed_instance() {
        let path = temp_socket("stale");
        drop(bind(&path).expect("first bind"));
        assert!(path.exists(), "the dropped listener left its file behind");
        bind(&path).expect("a dead socket file is replaced");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
