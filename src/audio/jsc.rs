use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;

const EJS_LIB_JS: &str = include_str!("../../resources/ejs/yt.solver.lib.min.js");
const EJS_CORE_JS: &str = include_str!("../../resources/ejs/yt.solver.core.min.js");
const PLAYER_TTL: Duration = Duration::from_secs(3600);
const FAILURE_BACKOFF: Duration = Duration::from_secs(300);

#[derive(Debug, Clone)]
pub struct PreparedPlayer {
    pub id: String,
    pub sts: u32,
    pub preprocessed_path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SolvedChallenges {
    pub n: Option<String>,
    pub sig: Option<String>,
}

pub struct JsChallengeSolver {
    cache_dir: PathBuf,
    player_cache: AsyncMutex<Option<(PreparedPlayer, Instant)>>,
    last_failure: Mutex<Option<Instant>>,
}

impl JsChallengeSolver {
    pub fn new(cache_dir: PathBuf) -> Self {
        Self {
            cache_dir,
            player_cache: AsyncMutex::new(None),
            last_failure: Mutex::new(None),
        }
    }

    pub fn default_cache_dir() -> PathBuf {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
            .map(|h| {
                h.join("Library")
                    .join("Application Support")
                    .join("yt-rust")
                    .join("ejs")
            })
            .unwrap_or_else(|| std::env::temp_dir().join("yt-rust-ejs"))
    }

    pub async fn prepare_player(&self, http: &Client) -> Result<PreparedPlayer, String> {
        let mut guard = self.player_cache.lock().await;
        if let Some((player, cached_at)) = guard.as_ref() {
            if cached_at.elapsed() < PLAYER_TTL && player.preprocessed_path.exists() {
                return Ok(player.clone());
            }
        }
        if let Some(failed_at) = *self.last_failure.lock().expect("last_failure lock poisoned") {
            if failed_at.elapsed() < FAILURE_BACKOFF {
                return Err("YouTube player script preparation recently failed; backing off".to_owned());
            }
        }

        match self.fetch_and_prepare(http).await {
            Ok(player) => {
                *guard = Some((player.clone(), Instant::now()));
                *self.last_failure.lock().expect("last_failure lock poisoned") = None;
                Ok(player)
            }
            Err(err) => {
                *self.last_failure.lock().expect("last_failure lock poisoned") = Some(Instant::now());
                Err(err)
            }
        }
    }

    async fn fetch_and_prepare(&self, http: &Client) -> Result<PreparedPlayer, String> {
        let iframe_js = http
            .get("https://www.youtube.com/iframe_api")
            .send()
            .await
            .map_err(|e| format!("fetch iframe_api: {e}"))?
            .error_for_status()
            .map_err(|e| format!("iframe_api status: {e}"))?
            .text()
            .await
            .map_err(|e| format!("read iframe_api: {e}"))?;

        let id = extract_player_id(&iframe_js.replace("\\/", "/"))
            .ok_or_else(|| "could not find player version in iframe_api".to_owned())?;

        // TVHTML5 requires the 8-digit STS *tcl player JS variant
        let script_path = self.cache_dir.join(format!("{id}_tcl.js"));
        let sts_path = self.cache_dir.join(format!("{id}_tcl.sts"));

        if let Some(sts) = fs::read_to_string(&sts_path)
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|_| script_path.exists())
        {
            return Ok(PreparedPlayer {
                id,
                sts,
                preprocessed_path: script_path,
            });
        }

        let base_url = format!("https://www.youtube.com/s/player/{id}/player_ias_tcl.vflset/en_US/base.js");
        let base_js = http
            .get(&base_url)
            .send()
            .await
            .map_err(|e| format!("fetch base.js: {e}"))?
            .error_for_status()
            .map_err(|e| format!("base.js status: {e}"))?
            .text()
            .await
            .map_err(|e| format!("read base.js: {e}"))?;

        let sts = extract_signature_timestamp(&base_js)
            .ok_or_else(|| format!("missing signatureTimestamp in player {id}"))?;

        let preprocessed = tokio::task::spawn_blocking(move || preprocess_base_js(&base_js))
            .await
            .map_err(|e| format!("preprocess task panicked: {e}"))??;

        let _ = prune_cache_dir(&self.cache_dir);
        fs::create_dir_all(&self.cache_dir)
            .map_err(|e| format!("create ejs cache dir: {e}"))?;
        fs::write(&script_path, preprocessed)
            .map_err(|e| format!("write preprocessed player: {e}"))?;
        fs::write(&sts_path, sts.to_string())
            .map_err(|e| format!("write sts cache: {e}"))?;

        Ok(PreparedPlayer {
            id,
            sts,
            preprocessed_path: script_path,
        })
    }

    pub async fn solve(
        &self,
        player: &PreparedPlayer,
        n: Option<String>,
        sig: Option<String>,
    ) -> Result<SolvedChallenges, String> {
        if n.is_none() && sig.is_none() {
            return Ok(SolvedChallenges { n: None, sig: None });
        }
        let path = player.preprocessed_path.clone();
        tokio::task::spawn_blocking(move || {
            let preprocessed = fs::read_to_string(&path)
                .map_err(|e| format!("read preprocessed player: {e}"))?;
            solve_with_preprocessed(&preprocessed, n.as_deref(), sig.as_deref())
        })
        .await
        .map_err(|e| format!("solve task panicked: {e}"))?
    }
}

fn prune_cache_dir(dir: &Path) -> std::io::Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        if let Ok(entry) = entry {
            let _ = fs::remove_file(entry.path());
        }
    }
    Ok(())
}

pub fn extract_player_id(iframe_api: &str) -> Option<String> {
    let marker = "/s/player/";
    let idx = iframe_api.find(marker)?;
    let rest = &iframe_api[idx + marker.len()..];
    let end = rest.find('/')?;
    let id = &rest[..end];
    if !id.is_empty() && id.len() <= 32 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        Some(id.to_owned())
    } else {
        None
    }
}

pub fn extract_signature_timestamp(base_js: &str) -> Option<u32> {
    let marker = "signatureTimestamp:";
    let idx = base_js.find(marker)?;
    let digits: String = base_js[idx + marker.len()..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

#[derive(Serialize)]
struct PreprocessInput<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    player: &'a str,
    output_preprocessed: bool,
    requests: &'static [ChallengeRequest<'static>],
}

#[derive(Serialize)]
struct SolveInput<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    preprocessed_player: &'a str,
    requests: Vec<ChallengeRequest<'a>>,
}

#[derive(Serialize)]
struct ChallengeRequest<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    challenges: Vec<&'a str>,
}

#[derive(Deserialize)]
struct SolverOutput {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    preprocessed_player: Option<String>,
    #[serde(default)]
    responses: Vec<SolverResponse>,
}

#[derive(Deserialize)]
struct SolverResponse {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    data: HashMap<String, String>,
}

// core pulls meriyah and astring through `require`; the lib bundle defines them on `lib.lib`
const EJS_REQUIRE_SHIM: &str = r#"
function require(name) {
    const result = (lib && lib.lib ? lib.lib : lib)[name];
    if (!result) {
        throw new Error("Missing library: " + name);
    }
    return result;
}
if (typeof structuredClone !== "function") {
    globalThis.structuredClone = (x) => JSON.parse(JSON.stringify(x));
}
"#;

// system javascriptcore jits the solver; quickjs took ~100 s to preprocess one base.js, jsc ~1.5 s
#[cfg(target_os = "macos")]
fn run_solver(input_json: &str) -> Result<String, String> {
    use objc2::AnyThread;
    use objc2_foundation::NSString;
    use objc2_javascript_core::{JSContext, JSValue};

    fn eval(ctx: &JSContext, script: &str, what: &str) -> Result<objc2::rc::Retained<JSValue>, String> {
        let value = unsafe { ctx.evaluateScript(Some(&NSString::from_str(script))) };
        if let Some(exc) = unsafe { ctx.exception() } {
            let detail = unsafe { exc.toString() }.map(|s| s.to_string()).unwrap_or_default();
            unsafe { ctx.setException(None) };
            return Err(format!("{what}: {detail}"));
        }
        value.ok_or_else(|| format!("{what}: no result"))
    }

    objc2::rc::autoreleasepool(|_| {
        let ctx = unsafe { JSContext::init(JSContext::alloc()) };
        eval(&ctx, EJS_LIB_JS, "eval ejs lib")?;
        eval(&ctx, EJS_REQUIRE_SHIM, "eval ejs shims")?;
        eval(&ctx, EJS_CORE_JS, "eval ejs core")?;
        let input = NSString::from_str(input_json);
        let key = NSString::from_str("__YT_RUST_EJS_INPUT__");
        unsafe { ctx.setObject_forKeyedSubscript(Some(&input), Some(&key)) };
        let out = eval(
            &ctx,
            "JSON.stringify(jsc.default(JSON.parse(__YT_RUST_EJS_INPUT__)))",
            "run ejs solver",
        )?;
        unsafe { out.toString() }
            .map(|s| s.to_string())
            .ok_or_else(|| "ejs solver returned no string".to_owned())
    })
}

#[cfg(not(target_os = "macos"))]
fn run_solver(_input_json: &str) -> Result<String, String> {
    Err("the YouTube challenge solver needs JavaScriptCore".to_owned())
}

fn eval_ejs(input_json: &str) -> Result<SolverOutput, String> {
    let raw_output = run_solver(input_json)?;
    let parsed: SolverOutput =
        serde_json::from_str(&raw_output).map_err(|e| format!("parse ejs output: {e}"))?;
    if parsed.kind == "error" {
        return Err(parsed
            .error
            .unwrap_or_else(|| "unknown ejs solver error".to_owned()));
    }
    Ok(parsed)
}

fn preprocess_base_js(base_js: &str) -> Result<String, String> {
    let input = PreprocessInput {
        kind: "player",
        player: base_js,
        output_preprocessed: true,
        requests: &[],
    };
    let json = serde_json::to_string(&input).map_err(|e| format!("serialize preprocess: {e}"))?;
    let output = eval_ejs(&json)?;
    output
        .preprocessed_player
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "ejs did not return preprocessed_player".to_owned())
}

fn solve_with_preprocessed(
    preprocessed: &str,
    n: Option<&str>,
    sig: Option<&str>,
) -> Result<SolvedChallenges, String> {
    let mut requests = Vec::new();
    if let Some(n_val) = n {
        requests.push(ChallengeRequest {
            kind: "n",
            challenges: vec![n_val],
        });
    }
    if let Some(sig_val) = sig {
        requests.push(ChallengeRequest {
            kind: "sig",
            challenges: vec![sig_val],
        });
    }
    let input = SolveInput {
        kind: "preprocessed",
        preprocessed_player: preprocessed,
        requests,
    };
    let json = serde_json::to_string(&input).map_err(|e| format!("serialize solve: {e}"))?;
    let output = eval_ejs(&json)?;

    let mut resp_iter = output.responses.into_iter();
    let solved_n = if let Some(n_val) = n {
        let resp = resp_iter
            .next()
            .ok_or_else(|| "missing n challenge response".to_owned())?;
        if resp.kind == "error" {
            return Err(format!(
                "n challenge failed: {}",
                resp.error.unwrap_or_else(|| "unknown error".to_owned())
            ));
        }
        Some(
            resp.data
                .get(n_val)
                .cloned()
                .ok_or_else(|| "n challenge missing result".to_owned())?,
        )
    } else {
        None
    };

    let solved_sig = if let Some(sig_val) = sig {
        let resp = resp_iter
            .next()
            .ok_or_else(|| "missing sig challenge response".to_owned())?;
        if resp.kind == "error" {
            return Err(format!(
                "sig challenge failed: {}",
                resp.error.unwrap_or_else(|| "unknown error".to_owned())
            ));
        }
        Some(
            resp.data
                .get(sig_val)
                .cloned()
                .ok_or_else(|| "sig challenge missing result".to_owned())?,
        )
    } else {
        None
    };

    Ok(SolvedChallenges {
        n: solved_n,
        sig: solved_sig,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_player_id_and_signature_timestamp() {
        let iframe = r#"var scriptUrl = 'https:\/\/www.youtube.com\/s\/player\/92eef845\/www-widgetapi.vflset\/www-widgetapi.js';"#;
        let normalized = iframe.replace("\\/", "/");
        assert_eq!(extract_player_id(&normalized).as_deref(), Some("92eef845"));

        let base = "var a = {signatureTimestamp:20412,foo:1};";
        assert_eq!(extract_signature_timestamp(base), Some(20412));
    }

    #[test]
    fn solver_reports_unknown_request_types_from_embedded_ejs() {
        let out = eval_ejs(r#"{"type":"preprocessed","preprocessed_player":"var x = 1;","requests":[]}"#);
        // an empty player has no n/sig functions, but reaching ejs proves lib + core loaded
        if let Err(e) = out {
            assert!(!e.contains("eval ejs"), "{e}");
        }
    }

    // downloads the live player script; run with `cargo test -- --ignored live_`
    #[test]
    #[ignore]
    fn live_prepares_current_player_and_solves_challenges() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let dir = std::env::temp_dir().join(format!("yt-rust-ejs-live-{}", std::process::id()));
        let solver = JsChallengeSolver::new(dir.clone());
        let http = Client::new();
        let t = Instant::now();
        let player = rt.block_on(solver.prepare_player(&http)).unwrap();
        eprintln!("prepare {:?} preprocessed {} bytes", t.elapsed(), fs::metadata(&player.preprocessed_path).unwrap().len());
        let t = Instant::now();
        assert!(player.sts > 20_000, "sts {}", player.sts);
        let solved = rt
            .block_on(solver.solve(&player, Some("ZdZIqFPQK-Ty8wId".into()), Some("A".repeat(100))))
            .unwrap();
        eprintln!("solve {:?}", t.elapsed());
        let n = solved.n.unwrap();
        assert!(!n.is_empty() && n != "ZdZIqFPQK-Ty8wId", "n {n}");
        assert!(solved.sig.is_some_and(|s| !s.is_empty()));
        let _ = fs::remove_dir_all(dir);
    }
}
