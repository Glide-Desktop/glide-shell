mod bundle;
mod ingest;
mod journal;
mod mcp;
mod server;
mod store;

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::Result;
use glide_log_ipc::{LogEntry, crash_bundle_dirs, logs_dir, socket_path, state_dir};
use tokio::sync::{broadcast, mpsc};

use crate::{ingest::Ingested, mcp::McpConfig, server::DaemonContext, store::LogStore};

const REPEAT_COOLDOWN: Duration = Duration::from_hours(1);

const USAGE: &str = r"glide-logd — Glide log collector, crash bundler, and MCP server

USAGE:
    glide-logd [OPTIONS]

OPTIONS:
    --mcp               Run stdio JSON-RPC 2.0 MCP server (with offline fallback)
    --socket <PATH>     Override Unix socket path (default: $XDG_RUNTIME_DIR/glide-logd.sock)
    --state-dir <DIR>   Override Glide state directory (default: $XDG_STATE_HOME/glide)
    -h, --help          Show this help
    -V, --version       Show version
";

struct CliOptions {
    mcp_mode: bool,
    socket_override: Option<PathBuf>,
    state_dir_override: Option<PathBuf>,
}

fn parse_cli() -> Result<Option<CliOptions>> {
    let mut args = std::env::args().skip(1);
    let mut opts = CliOptions { mcp_mode: false, socket_override: None, state_dir_override: None };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--mcp" => opts.mcp_mode = true,
            "--socket" => {
                let val = args.next().ok_or_else(|| anyhow::anyhow!("--socket requires a path"))?;
                opts.socket_override = Some(PathBuf::from(val));
            }
            "--state-dir" => {
                let val = args.next().ok_or_else(|| anyhow::anyhow!("--state-dir requires a path"))?;
                opts.state_dir_override = Some(PathBuf::from(val));
            }
            "-h" | "--help" => {
                print!("{USAGE}");
                return Ok(None);
            }
            "-V" | "--version" => {
                println!("glide-logd {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            other => anyhow::bail!("unknown argument: {other}\n\n{USAGE}"),
        }
    }
    Ok(Some(opts))
}

fn resolve_paths(opts: &CliOptions) -> Result<(PathBuf, PathBuf, Option<PathBuf>, Vec<PathBuf>)> {
    let state = opts
        .state_dir_override
        .clone()
        .or_else(state_dir)
        .or_else(|| glide_config::state_home().map(|d| d.join("glide")))
        .ok_or_else(|| anyhow::anyhow!("cannot determine Glide state directory (set XDG_STATE_HOME or HOME)"))?;
    let logs = if opts.state_dir_override.is_some() {
        state.join("logs")
    } else {
        logs_dir().unwrap_or_else(|| state.join("logs"))
    };
    let sock = opts.socket_override.clone().or_else(socket_path);
    let mut bdirs = crash_bundle_dirs();
    let state_bundles = state.join("crash-bundles");
    if !bdirs.contains(&state_bundles) {
        bdirs.push(state_bundles);
    }
    Ok((state, logs, sock, bdirs))
}

fn main() -> Result<()> {
    let Some(opts) = parse_cli()? else {
        return Ok(());
    };
    let (state_dir, logs_dir, sock_opt, bundle_dirs) = resolve_paths(&opts)?;

    if opts.mcp_mode {
        let cfg = McpConfig { socket_path: sock_opt, state_dir, logs_dir, bundle_dirs };
        return mcp::run_stdio(&cfg);
    }

    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let socket = sock_opt.ok_or_else(|| {
        anyhow::anyhow!("cannot determine socket path (set XDG_RUNTIME_DIR, GLIDE_LOGD_SOCK, or --socket)")
    })?;

    let store = LogStore::open(&logs_dir)?;
    let cursor = |source| store.get_meta(&journal::cursor_key(source)).ok().flatten();
    let (user_cursor, kernel_cursor) = (cursor(journal::USER_SOURCE), cursor(journal::KERNEL_SOURCE));
    bundle::make_bundles_private(&bundle_dirs);
    let store = Arc::new(Mutex::new(store));
    let (live_tx, _) = broadcast::channel::<LogEntry>(2048);
    let ctx = Arc::new(DaemonContext { store: Arc::clone(&store), state_dir: state_dir.clone(), bundle_dirs, live_tx });

    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async move {
        let (ingest_tx, mut ingest_rx) = mpsc::channel::<Ingested>(4096);

        ingest::spawn_file_ingester(state_dir, Arc::clone(&store), ingest_tx.clone());
        journal::spawn_journal_streams(ingest_tx, user_cursor, kernel_cursor);

        let store_for_retention = Arc::clone(&store);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_hours(1));
            interval.tick().await;
            loop {
                interval.tick().await;
                let s = Arc::clone(&store_for_retention);
                let _ = tokio::task::spawn_blocking(move || {
                    if let Ok(guard) = s.lock() {
                        let _ = guard.apply_retention(None, None, false);
                    }
                })
                .await;
            }
        });

        let ctx_for_consumer = Arc::clone(&ctx);
        tokio::spawn(async move {
            let mut cooldowns: HashMap<String, Instant> = HashMap::new();
            let mut buffer: Vec<Ingested> = Vec::with_capacity(64);

            loop {
                let received = if buffer.is_empty() {
                    Ok(ingest_rx.recv().await)
                } else {
                    tokio::time::timeout(Duration::from_millis(200), ingest_rx.recv()).await
                };
                match received {
                    Ok(Some(ingested)) => {
                        buffer.push(ingested);
                        if buffer.len() >= 64 {
                            flush_ingested_batch(&ctx_for_consumer, &mut buffer, &mut cooldowns).await;
                        }
                    }
                    Ok(None) => {
                        if !buffer.is_empty() {
                            flush_ingested_batch(&ctx_for_consumer, &mut buffer, &mut cooldowns).await;
                        }
                        break;
                    }
                    Err(_) => flush_ingested_batch(&ctx_for_consumer, &mut buffer, &mut cooldowns).await,
                }
            }
        });

        server::serve(&socket, ctx).await
    })
}

fn store_batch(store: &Mutex<LogStore>, batch: Vec<Ingested>) -> Vec<LogEntry> {
    let mut cursors = HashMap::new();
    let mut entries = Vec::with_capacity(batch.len());
    for Ingested { entry, cursor } in batch {
        if let Some(cursor) = cursor {
            cursors.insert(journal::cursor_key(&entry.source), cursor);
        }
        entries.push(entry);
    }
    let Ok(mut guard) = store.lock() else {
        return entries;
    };
    let Ok(stored) = guard.insert_batch(&entries) else {
        return entries;
    };
    for (key, cursor) in cursors {
        let _ = guard.set_meta(&key, &cursor);
    }
    stored
}

fn bundle_allowed(cooldowns: &mut HashMap<String, Instant>, reason: &str, message: &str, now: Instant) -> bool {
    let crash = matches!(reason, "panic" | "service-crash");
    let spacing = if reason == "panic" { Duration::from_secs(2) } else { Duration::from_secs(15) };
    let repeated = format!("{reason}\n{message}");
    let within = |key: &str, cooldown| cooldowns.get(key).is_some_and(|last| now.duration_since(*last) < cooldown);
    if within(reason, spacing) || (!crash && within(&repeated, REPEAT_COOLDOWN)) {
        return false;
    }
    cooldowns.retain(|_, last| now.duration_since(*last) < REPEAT_COOLDOWN);
    cooldowns.insert(reason.to_owned(), now);
    if !crash {
        cooldowns.insert(repeated, now);
    }
    true
}

async fn flush_ingested_batch(
    ctx: &Arc<DaemonContext>, buffer: &mut Vec<Ingested>, cooldowns: &mut HashMap<String, Instant>,
) {
    let batch = std::mem::take(buffer);
    let store = Arc::clone(&ctx.store);
    let stored = tokio::task::spawn_blocking(move || store_batch(&store, batch)).await.unwrap_or_default();

    let mut trigger_reason: Option<String> = None;
    for entry in stored {
        if trigger_reason.is_none()
            && let Some(reason) = bundle::detect_trigger(&entry)
            && bundle_allowed(cooldowns, &reason, &entry.message, Instant::now())
        {
            trigger_reason = Some(reason);
        }
        let _ = ctx.live_tx.send(entry);
    }

    if let Some(reason) = trigger_reason {
        let ctx_clone = Arc::clone(ctx);
        tokio::task::spawn_blocking(move || match ctx_clone.create_bundle_now(&reason) {
            Ok(summary) => {
                tracing::warn!(
                    bundle_id = %summary.id,
                    reason = %summary.reason,
                    dir = %summary.dir_path,
                    "persisted crash bundle"
                );
            }
            Err(err) => {
                tracing::error!(reason = %reason, error = %err, "failed to persist crash bundle");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_error_asks_for_one_bundle_an_hour_and_a_crash_always_does() {
        let mut cooldowns = HashMap::new();
        let start = Instant::now();
        let mut allowed = |reason: &str, message: &str, secs: u64| {
            bundle_allowed(&mut cooldowns, reason, message, start + Duration::from_secs(secs))
        };
        assert!(allowed("compositor-error", "a", 0));
        assert!(!allowed("compositor-error", "b", 10), "bundles of one kind keep their distance");
        assert!(allowed("compositor-error", "b", 20));
        assert!(!allowed("compositor-error", "a", 3_000), "nothing new to keep");
        assert!(allowed("compositor-error", "a", 3_700));
        assert!(allowed("service-crash", "glide.service: Main process exited", 0));
        assert!(allowed("service-crash", "glide.service: Main process exited", 60));
        assert!(allowed("panic", "panicked at", 60));
        assert!(allowed("panic", "panicked at", 63));
    }

    #[test]
    fn a_stored_journal_line_leaves_its_position_for_the_next_start() {
        let dir = std::env::temp_dir().join(format!("glide-logd-cursor-{}", std::process::id()));
        let store = Mutex::new(LogStore::open(&dir).unwrap());
        let line = |cursor: &str| Ingested {
            entry: journal::parse_journal_entry(
                &serde_json::json!({ "MESSAGE": "hello", "__REALTIME_TIMESTAMP": "1700000000123000" }),
                journal::USER_SOURCE,
                false,
            )
            .unwrap(),
            cursor: Some(cursor.to_owned()),
        };
        assert_eq!(store_batch(&store, vec![line("s=1;i=1"), line("s=1;i=2")]).len(), 2);
        let guard = store.lock().unwrap();
        let cursor = |source| guard.get_meta(&journal::cursor_key(source)).unwrap();
        assert_eq!(cursor(journal::USER_SOURCE).as_deref(), Some("s=1;i=2"));
        assert_eq!(cursor(journal::KERNEL_SOURCE), None);
        drop(guard);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
