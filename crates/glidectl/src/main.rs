mod logs;

use std::{
    io::{BufReader, ErrorKind, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    time::Duration,
};

use glide_ipc::{Event, Request, Response, WindowSelector, WorkspaceTarget};

const IO_TIMEOUT: Duration = Duration::from_secs(10);
const PICK_TIMEOUT: Duration = Duration::from_mins(5);

#[derive(Debug, PartialEq, Eq)]
pub struct CliArgs {
    pub json_output: bool,
    pub subcommand_args: Vec<String>,
}

pub fn parse_cli_args(args: &[String]) -> anyhow::Result<CliArgs> {
    if args.len() < 2 {
        anyhow::bail!("No command specified");
    }

    let flags = args[1..].iter().take_while(|arg| *arg == "--json").count();
    let mut json_output = flags > 0;
    let mut subcommand_args = args[1 + flags..].to_vec();
    if subcommand_args.is_empty() {
        anyhow::bail!("No subcommand specified");
    }

    if subcommand_args.first().map(String::as_str) != Some("exec")
        && let Some(pos) = subcommand_args.iter().position(|a| a == "--json")
    {
        json_output = true;
        subcommand_args.remove(pos);
    }

    Ok(CliArgs { json_output, subcommand_args })
}

fn main() {
    let code = match run() {
        Ok(code) => code,
        Err(error) if broken_pipe(&error) => 0,
        Err(error) => {
            eprintln!("Error: {error:?}");
            1
        }
    };
    std::process::exit(code);
}

fn broken_pipe(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.downcast_ref::<std::io::Error>().is_some_and(|io| io.kind() == ErrorKind::BrokenPipe))
}

fn run() -> anyhow::Result<i32> {
    let Some(args) = std::env::args_os().map(|arg| arg.into_string().ok()).collect::<Option<Vec<String>>>() else {
        eprintln!("glidectl: arguments must be valid UTF-8");
        return Ok(1);
    };
    let Ok(cli) = parse_cli_args(&args) else {
        eprintln!("{USAGE}");
        return Ok(1);
    };
    let mut out = std::io::stdout().lock();

    if is_help(&cli.subcommand_args[0]) {
        write!(out, "{USAGE}")?;
        return Ok(0);
    }

    if cli.subcommand_args[0] == "tokens" {
        writeln!(out, "{}", tokens(&cli.subcommand_args[1..])?)?;
        return Ok(0);
    }

    if cli.subcommand_args[0] == "logs" {
        return logs::run_logs(&mut out, &cli.subcommand_args[1..], cli.json_output);
    }

    let request = parse_args(&cli.subcommand_args)?;
    let socket_path = find_socket_path()?;

    if matches!(request, Request::Subscribe) {
        run_subscribe(&mut out, &socket_path, cli.json_output)?;
        return Ok(0);
    }

    let (_, response) = exchange(&socket_path, &request)?;

    if cli.json_output {
        writeln!(out, "{}", serde_json::to_string_pretty(&response)?)?;
    } else {
        print_response(&mut out, &response)?;
    }
    out.flush()?;

    Ok(i32::from(is_failure(&response)))
}

#[must_use]
pub fn is_help(word: &str) -> bool {
    matches!(word, "-h" | "--help" | "help")
}

#[must_use]
pub fn printable(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() {
            shown.extend(c.escape_default());
        } else {
            shown.push(c);
        }
    }
    shown
}

pub fn tokens(args: &[String]) -> anyhow::Result<String> {
    let mut appearance = glide_theme::Appearance::default();
    let mut accent = glide_theme::Accent::default();
    for arg in args {
        if let Some(value) = glide_theme::Appearance::from_key(arg) {
            appearance = value;
        } else if let Some(value) = glide_theme::Accent::from_key(arg) {
            accent = value;
        } else {
            anyhow::bail!("unknown appearance or accent {arg:?}");
        }
    }
    Ok(glide_theme::data::json(&glide_theme::Tokens::new(appearance, accent)))
}

#[must_use]
pub fn is_failure(response: &Response) -> bool {
    matches!(response, Response::Error { .. } | Response::Unknown)
}

fn connect(socket_path: &PathBuf) -> anyhow::Result<UnixStream> {
    let stream = UnixStream::connect(socket_path)?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    Ok(stream)
}

const fn answer_timeout(request: &Request) -> Duration {
    if matches!(request, Request::ScreenShareStart { .. }) { PICK_TIMEOUT } else { IO_TIMEOUT }
}

fn exchange(socket_path: &PathBuf, request: &Request) -> anyhow::Result<(BufReader<UnixStream>, Response)> {
    let mut json = serde_json::to_string(request)?;
    json.push('\n');

    let mut reader = BufReader::new(connect(socket_path)?);
    reader.get_mut().write_all(json.as_bytes())?;
    reader.get_mut().flush()?;
    reader.get_ref().set_read_timeout(Some(answer_timeout(request)))?;

    let mut line = String::new();
    glide_ipc::client::read_line(&mut reader, &mut line)?;
    Ok((reader, serde_json::from_str(&line)?))
}

fn run_subscribe(out: &mut impl Write, socket_path: &PathBuf, json_output: bool) -> anyhow::Result<()> {
    let (mut reader, response) = exchange(socket_path, &Request::Subscribe)?;
    if !matches!(response, Response::Subscribed) {
        anyhow::bail!("subscribe request was not accepted: {response:?}");
    }
    reader.get_ref().set_read_timeout(None)?;

    if !json_output {
        eprintln!("Subscribed. Waiting for events (Ctrl+C to stop)...");
    }

    let mut line = String::new();
    loop {
        line.clear();
        if glide_ipc::client::read_line(&mut reader, &mut line)? == 0 {
            if !json_output {
                eprintln!("Connection closed by the compositor.");
            }
            return Ok(());
        }

        let event: Event = match serde_json::from_str(line.trim()) {
            Ok(event) => event,
            Err(err) => {
                eprintln!("warning: could not parse an event line: {err}");
                continue;
            }
        };

        if json_output {
            writeln!(out, "{}", serde_json::to_string(&event)?)?;
        } else {
            writeln!(out, "{}", format_event(&event))?;
        }
        out.flush()?;
    }
}

fn format_event(event: &Event) -> String {
    match event {
        Event::WindowOpened { id } => format!("window opened: {id}"),
        Event::WindowClosed { id } => format!("window closed: {id}"),
        Event::TitleChanged { id, title } => format!("window {id} title changed: {title:?}"),
        Event::AppIdChanged { id, app_id } => format!("window {id} app-id changed: {app_id:?}"),
        Event::FocusChanged { id: Some(id) } => format!("focus changed: window {id}"),
        Event::FocusChanged { id: None } => "focus changed: none".to_string(),
        Event::WorkspaceChanged { id } => format!("workspace changed: {id}"),
        Event::OutputChanged => "output changed".to_string(),
        Event::LayoutChanged { index, name } => format!("layout changed: {index} ({})", printable(name)),
        Event::Gesture { sample } => format!(
            "gesture: {:?} {:?} {} fingers ({:.0}, {:.0}) {:?}",
            sample.kind, sample.phase, sample.fingers, sample.dx, sample.dy, sample.action
        ),
        Event::RecordingStateChanged { active: true, .. } => "recording started".to_string(),
        Event::RecordingStateChanged { active: false, path: Some(path) } => {
            format!("recording saved: {}", printable(path))
        }
        Event::RecordingStateChanged { active: false, path: None } => "recording stopped".to_string(),
        Event::ScreenShareStateChanged { stream_id, active: true, source_kind, app_id } => {
            match (source_kind, app_id) {
                (Some(kind), Some(app)) => {
                    format!("screen share started: stream {stream_id} ({kind:?}) by {}", printable(app))
                }
                (Some(kind), None) => format!("screen share started: stream {stream_id} ({kind:?})"),
                (None, Some(app)) => {
                    format!("screen share started: stream {stream_id} by {}", printable(app))
                }
                (None, None) => format!("screen share started: stream {stream_id}"),
            }
        }
        Event::ScreenShareStateChanged { stream_id, active: false, .. } => {
            format!("screen share stopped: stream {stream_id}")
        }
    }
}

const USAGE: &str = r"glidectl — CLI controller for Glide Wayland compositor

USAGE:
    glidectl [OPTIONS] <COMMAND>

COMMANDS:
    help                       Show this help
    ping                       Check connection to compositor
    quit                       Stop compositor
    workspace list             List all workspaces
    workspace switch <N|next|prev>  Switch to workspace (N is 1-indexed, e.g. 1..9)
    window list                List all open windows
    window focus <ID|focused>  Focus window by ID or focused
    window move <N|next|prev>  Move focused window to workspace
    reload                     Apply the current settings again
    lock                       Lock the screen
    record [start|stop|status] Start, stop, or query screen recording
    share [start|stop [ID]|status] Start, stop, or query screen sharing
    inhibitors                 List what keeps the screen from going dark
    action <name>              Run a named shell action, as a keybind would (e.g. screen-mirroring)
    exec <command...>          Execute shell command
    subscribe                  Stream window/focus/workspace events until Ctrl+C
    dpms <on|off>              Turn the outputs on or blank them
    layout [get|next]          Read or cycle the active keyboard layout
    outputs                    List connected outputs with mode, scale and position
    night-light <on|off|status>  Turn night light on or off, or show its state
    tokens [light|dark] [ACCENT]  Print the design tokens as JSON (no session needed)
    logs <query|sessions|bundles|tail|retention|gpu|stats|mcp>
                               Inspect Glide logs, crash bundles, retention, or start MCP server

OPTIONS:
    --json                     Output response as raw JSON
";

fn find_socket_path() -> anyhow::Result<PathBuf> {
    glide_ipc::client::socket_path().filter(|path| path.exists()).ok_or_else(|| {
        anyhow::anyhow!(
            "Glide IPC socket not found. Is Glide running, and are GLIDE_IPC_SOCK \
             or WAYLAND_DISPLAY + XDG_RUNTIME_DIR set?"
        )
    })
}

#[must_use]
pub fn shell_quote(word: &str) -> String {
    let safe = !word.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:,+@%".contains(c));
    if safe { word.to_string() } else { format!("'{}'", word.replace('\'', r"'\''")) }
}

#[must_use]
pub fn exec_command(words: &[String]) -> String {
    match words {
        [single] => single.clone(),
        many => many.iter().map(|word| shell_quote(word)).collect::<Vec<_>>().join(" "),
    }
}

fn parse_args(args: &[String]) -> anyhow::Result<Request> {
    match args[0].as_str() {
        "ping" => Ok(Request::Ping),
        "quit" => Ok(Request::Quit),
        "reload" => Ok(Request::Reload),
        "lock" => Ok(Request::Lock),
        "record" => match args.get(1).map(String::as_str) {
            Some("start") | None => Ok(Request::ScreenRecord),
            Some("stop") => Ok(Request::StopRecording),
            Some("status") => Ok(Request::RecordingStatus),
            _ => anyhow::bail!("Usage: glidectl record [start|stop|status]"),
        },
        "share" => match args.get(1).map(String::as_str) {
            Some("start") | None => {
                Ok(Request::ScreenShareStart { app_id: None, multiple: true, cursor: None, restore: None })
            }
            Some("stop") => {
                let stream_id = match args.get(2) {
                    Some(id) => Some(id.parse()?),
                    None => None,
                };
                Ok(Request::ScreenShareStop { stream_id })
            }
            Some("status") => Ok(Request::ScreenShareStatus),
            _ => anyhow::bail!("Usage: glidectl share [start|stop [stream_id]|status]"),
        },
        "inhibitors" => Ok(Request::IdleInhibitors),
        "action" => match args.get(1) {
            Some(name) => Ok(Request::Action { name: name.clone() }),
            None => anyhow::bail!("Usage: glidectl action <name>"),
        },
        "outputs" | "output" => Ok(Request::ListOutputs),
        "night-light" | "nightlight" => match args.get(1).map(String::as_str) {
            Some("on") => Ok(Request::NightLight { on: Some(true) }),
            Some("off") => Ok(Request::NightLight { on: Some(false) }),
            Some("status") | None => Ok(Request::NightLight { on: None }),
            _ => anyhow::bail!("Usage: glidectl night-light <on|off|status>"),
        },
        "subscribe" | "sub" => Ok(Request::Subscribe),
        "dpms" => match args.get(1).map(String::as_str) {
            Some("on") => Ok(Request::SetDpms { on: true }),
            Some("off") => Ok(Request::SetDpms { on: false }),
            _ => anyhow::bail!("Usage: glidectl dpms <on|off>"),
        },
        "layout" => match args.get(1).map(String::as_str) {
            Some("next" | "cycle") => Ok(Request::CycleLayout),
            Some("get") | None => Ok(Request::GetLayout),
            _ => anyhow::bail!("Usage: glidectl layout <get|next>"),
        },
        "exec" => {
            required(args, 1, "exec <command>")?;
            Ok(Request::Exec { command: exec_command(&args[1..]) })
        }
        "workspace" | "ws" => match required(args, 1, "workspace <list|switch>")? {
            "list" | "ls" => Ok(Request::ListWorkspaces),
            "switch" => Ok(Request::SwitchWorkspace {
                target: parse_workspace_target(required(args, 2, "workspace switch <N|next|prev>")?)?,
            }),
            other => anyhow::bail!("Unknown workspace subcommand: {other}"),
        },
        "window" | "win" => match required(args, 1, "window <list|focus|move>")? {
            "list" | "ls" => Ok(Request::ListWindows),
            "focus" => Ok(Request::FocusWindow {
                selector: match required(args, 2, "window focus <ID|focused>")? {
                    id if id.eq_ignore_ascii_case("focused") => WindowSelector::Focused,
                    id => WindowSelector::Id(id.parse()?),
                },
            }),
            "move" => Ok(Request::MoveWindow {
                window: WindowSelector::Focused,
                target: parse_workspace_target(required(args, 2, "window move <N|next|prev>")?)?,
            }),
            other => anyhow::bail!("Unknown window subcommand: {other}"),
        },
        other => anyhow::bail!("Unknown command: {other}"),
    }
}

fn required<'a>(args: &'a [String], index: usize, usage: &str) -> anyhow::Result<&'a str> {
    args.get(index).map(String::as_str).ok_or_else(|| anyhow::anyhow!("Usage: glidectl {usage}"))
}

fn parse_workspace_target(s: &str) -> anyhow::Result<WorkspaceTarget> {
    match s.to_lowercase().as_str() {
        "next" => Ok(WorkspaceTarget::Next),
        "prev" | "previous" => Ok(WorkspaceTarget::Previous),
        other => {
            let n: usize = other.parse()?;
            if n == 0 {
                anyhow::bail!("Workspace index is 1-indexed (1..9)");
            }
            Ok(WorkspaceTarget::Index(n - 1))
        }
    }
}

fn print_response(out: &mut impl Write, response: &Response) -> std::io::Result<()> {
    match response {
        Response::Ok => writeln!(out, "OK")?,
        Response::Pong => writeln!(out, "PONG")?,
        Response::Error { message } => eprintln!("Error: {}", printable(message)),
        Response::Subscribed => writeln!(out, "Subscribed")?,
        Response::Unknown => {
            eprintln!("Error: the compositor sent a response this glidectl does not understand");
        }
        Response::Layout { index, name } => writeln!(out, "{index} {}", printable(name))?,
        Response::NightLight { on } => writeln!(out, "{}", if *on { "on" } else { "off" })?,
        Response::Recording { active, elapsed_secs, path } => {
            if *active {
                if let Some(secs) = elapsed_secs {
                    writeln!(out, "recording ({secs}s)")?;
                } else {
                    writeln!(out, "recording")?;
                }
            } else if let Some(path) = path {
                writeln!(out, "{}", printable(path))?;
            } else {
                writeln!(out, "stopped")?;
            }
        }
        Response::ScreenShareStarted(info) => {
            let app = info.app_id.as_deref().map_or_else(|| "<unknown>".to_string(), printable);
            writeln!(
                out,
                "started stream {} (node {}, {:?}, {}x{}, {} windows, app {})",
                info.stream_id, info.node_id, info.source_kind, info.width, info.height, info.window_count, app
            )?;
        }
        Response::ScreenShareStatus { streams } => print_share_status(out, streams)?,
        Response::ActivationToken { token } => writeln!(out, "{token}")?,
        Response::Screenshot { path } => writeln!(out, "{path}")?,
        Response::Color { red, green, blue } => writeln!(out, "{red:.4} {green:.4} {blue:.4}")?,
        Response::QrCodes { codes } => {
            for code in codes {
                writeln!(out, "{}", code.expose())?;
            }
        }
        Response::IdleInhibitors { apps, caffeine } => {
            for app in apps {
                writeln!(out, "{}", printable(app))?;
            }
            if *caffeine {
                writeln!(out, "caffeine")?;
            }
        }
        Response::Outputs { list } => {
            writeln!(out, "{:<12} {:<28} {:<22} {:<7} {:<12}", "NAME", "MODEL", "MODE", "SCALE", "POSITION")?;
            writeln!(out, "{}", "-".repeat(84))?;
            for o in list {
                let model = printable(&format!("{} {}", o.make, o.model));
                let mode = format!("{}x{}@{:.2}", o.width, o.height, f64::from(o.refresh_mhz) / 1000.0);
                writeln!(
                    out,
                    "{:<12} {:<28} {:<22} {:<7} {},{}",
                    printable(&o.name),
                    model.trim(),
                    mode,
                    o.scale,
                    o.x,
                    o.y
                )?;
            }
        }
        Response::Workspaces { list } => {
            writeln!(out, "{:<5} {:<10} {:<8} {:<10}", "INDEX", "ID", "ACTIVE", "WINDOWS")?;
            writeln!(out, "{}", "-".repeat(35))?;
            for ws in list {
                writeln!(out, "{:<5} {:<10} {:<8} {:<10}", ws.index + 1, ws.id, star(ws.active), ws.window_count)?;
            }
        }
        Response::Windows { list } => {
            writeln!(
                out,
                "{:<6} {:<15} {:<10} {:<25} {:<8} {:<9}",
                "ID", "APP_ID", "WS_INDEX", "TITLE", "FOCUSED", "MINIMIZED"
            )?;
            writeln!(out, "{}", "-".repeat(78))?;
            for w in list {
                writeln!(
                    out,
                    "{:<6} {:<15} {:<10} {:<25} {:<8} {:<9}",
                    w.id,
                    w.app_id.as_deref().map_or_else(|| "<unknown>".to_string(), printable),
                    w.workspace_index + 1,
                    w.title.as_deref().map_or_else(|| "<untitled>".to_string(), printable),
                    star(w.focused),
                    star(w.minimized)
                )?;
            }
        }
    }
    Ok(())
}

fn star(on: bool) -> &'static str {
    if on { "*" } else { "" }
}

fn print_share_status(out: &mut impl Write, streams: &[glide_ipc::ShareStreamInfo]) -> std::io::Result<()> {
    if streams.is_empty() {
        writeln!(out, "no active screen share streams")?;
        return Ok(());
    }
    writeln!(
        out,
        "{:<10} {:<8} {:<16} {:<12} {:<8} {:<15}",
        "STREAM_ID", "NODE_ID", "KIND", "RESOLUTION", "WINDOWS", "APP_ID"
    )?;
    writeln!(out, "{}", "-".repeat(73))?;
    for s in streams {
        let res = format!("{}x{}", s.width, s.height);
        let kind = format!("{:?}", s.source_kind);
        let app = s.app_id.as_deref().map_or_else(|| "<unknown>".to_string(), printable);
        writeln!(
            out,
            "{:<10} {:<8} {:<16} {:<12} {:<8} {:<15}",
            s.stream_id, s.node_id, kind, res, s.window_count, app
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(words: &[&str]) -> Vec<String> {
        words.iter().map(ToString::to_string).collect()
    }

    fn parse(args: &[&str]) -> Request {
        parse_args(&words(args)).unwrap()
    }

    fn cli(args: &[&str]) -> CliArgs {
        parse_cli_args(&words(args)).unwrap()
    }

    fn exec(command: &str) -> Request {
        Request::Exec { command: command.into() }
    }

    #[test]
    fn test_parse_args() {
        assert_eq!(parse(&["ping"]), Request::Ping);
        assert_eq!(parse(&["quit"]), Request::Quit);
        assert_eq!(parse(&["workspace", "list"]), Request::ListWorkspaces);
        assert_eq!(
            parse(&["workspace", "switch", "2"]),
            Request::SwitchWorkspace { target: WorkspaceTarget::Index(1) }
        );
        assert_eq!(parse(&["exec", "alacritty"]), exec("alacritty"));
        assert_eq!(parse(&["exec", "notify-send", "a b"]), exec("notify-send 'a b'"));
        assert_eq!(parse(&["exec", "echo hi | wc -c"]), exec("echo hi | wc -c"));
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(parse(&["subscribe"]), Request::Subscribe);
        assert_eq!(parse(&["sub"]), Request::Subscribe);
        assert_eq!(parse(&["lock"]), Request::Lock);
        assert_eq!(parse(&["inhibitors"]), Request::IdleInhibitors);
        assert_eq!(parse(&["action", "screen-mirroring"]), Request::Action { name: "screen-mirroring".into() });
    }

    #[test]
    fn test_parse_cli_args_flags() {
        let first = cli(&["glidectl", "--json", "workspace", "list"]);
        assert!(first.json_output);
        assert_eq!(first.subcommand_args, vec!["workspace", "list"]);

        let trailing = cli(&["glidectl", "workspace", "list", "--json"]);
        assert!(trailing.json_output);
        assert_eq!(trailing.subcommand_args, vec!["workspace", "list"]);

        let in_exec = cli(&["glidectl", "exec", "my_script", "--json"]);
        assert!(!in_exec.json_output);
        assert_eq!(in_exec.subcommand_args, vec!["exec", "my_script", "--json"]);
        assert_eq!(parse_args(&in_exec.subcommand_args).unwrap(), exec("my_script --json"));

        let both = cli(&["glidectl", "--json", "exec", "my_script", "--json"]);
        assert!(both.json_output);
        assert_eq!(both.subcommand_args, vec!["exec", "my_script", "--json"]);
        assert_eq!(parse_args(&both.subcommand_args).unwrap(), exec("my_script --json"));
    }

    #[test]
    fn test_adversarial_cli_edge_cases() {
        assert!(parse_cli_args(&[]).is_err());
        assert!(parse_cli_args(&words(&["glidectl"])).is_err());
        assert!(parse_cli_args(&words(&["glidectl", "--json"])).is_err());

        let ws0 = cli(&["glidectl", "workspace", "switch", "0"]);
        assert!(parse_args(&ws0.subcommand_args).is_err());

        for (word, target) in [("prev", WorkspaceTarget::Previous), ("next", WorkspaceTarget::Next)] {
            let switch = cli(&["glidectl", "workspace", "switch", word]);
            assert_eq!(parse_args(&switch.subcommand_args).unwrap(), Request::SwitchWorkspace { target });
        }

        let focused = cli(&["glidectl", "window", "focus", "focused"]);
        assert_eq!(
            parse_args(&focused.subcommand_args).unwrap(),
            Request::FocusWindow { selector: WindowSelector::Focused }
        );

        let by_id = cli(&["glidectl", "--json", "window", "focus", "42"]);
        assert!(by_id.json_output);
        assert_eq!(
            parse_args(&by_id.subcommand_args).unwrap(),
            Request::FocusWindow { selector: WindowSelector::Id(42) }
        );

        let moved = cli(&["glidectl", "window", "move", "3", "--json"]);
        assert!(moved.json_output);
        assert_eq!(
            parse_args(&moved.subcommand_args).unwrap(),
            Request::MoveWindow { window: WindowSelector::Focused, target: WorkspaceTarget::Index(2) }
        );

        let unknown = cli(&["glidectl", "unknown_cmd"]);
        assert!(parse_args(&unknown.subcommand_args).is_err());
    }

    #[test]
    fn tokens_take_an_appearance_and_an_accent_in_any_order() {
        let sheet = tokens(&words(&["teal", "light"])).unwrap();
        assert!(sheet.contains("\"appearance\":\"light\"") && sheet.contains("\"accent\":\"teal\""));
        assert!(tokens(&words(&["mauve"])).is_err());
    }

    #[test]
    fn client_strings_in_tables_cannot_carry_terminal_escapes() {
        assert_eq!(printable("Firefox"), "Firefox");
        assert_eq!(printable("évite — ok"), "évite — ok");
        assert_eq!(printable("x\u{1b}]0;pwned\u{7}\ny"), r"x\u{1b}]0;pwned\u{7}\ny");
        let windows = Response::Windows {
            list: vec![glide_ipc::WindowInfo {
                id: 1,
                app_id: Some("app\rid".into()),
                title: Some("evil\u{1b}[2J".into()),
                workspace_index: 0,
                focused: false,
                minimized: false,
            }],
        };
        let mut out = Vec::new();
        print_response(&mut out, &windows).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(!text.chars().any(|c| c.is_control() && c != '\n'), "{text:?}");
    }

    #[test]
    fn a_closed_pipe_is_a_quiet_exit() {
        let error = anyhow::Error::from(std::io::Error::from(ErrorKind::BrokenPipe));
        assert!(broken_pipe(&error));
        assert!(!broken_pipe(&anyhow::anyhow!("socket not found")));
    }

    #[test]
    fn help_is_a_command_of_its_own() {
        for word in ["help", "--help", "-h"] {
            assert!(is_help(&cli(&["glidectl", word]).subcommand_args[0]));
        }
        assert!(USAGE.contains("\n    help "));
    }

    #[test]
    fn usage_lists_night_light_with_the_arguments_it_parses() {
        assert!(USAGE.contains("\n    night-light <on|off|status>  "));
        assert_eq!(parse(&["night-light", "on"]), Request::NightLight { on: Some(true) });
        assert_eq!(parse(&["night-light", "off"]), Request::NightLight { on: Some(false) });
        assert_eq!(parse(&["night-light", "status"]), Request::NightLight { on: None });
    }

    #[test]
    fn usage_lists_record_and_parses_recording_subcommands() {
        assert!(USAGE.contains("\n    record [start|stop|status] "));
        assert_eq!(parse(&["record"]), Request::ScreenRecord);
        assert_eq!(parse(&["record", "start"]), Request::ScreenRecord);
        assert_eq!(parse(&["record", "stop"]), Request::StopRecording);
        assert_eq!(parse(&["record", "status"]), Request::RecordingStatus);
        assert!(parse_args(&words(&["record", "invalid"])).is_err());
    }

    #[test]
    fn recording_responses_format_active_and_stopped_states() {
        let mut out = Vec::new();
        print_response(&mut out, &Response::Recording { active: true, elapsed_secs: Some(15), path: None }).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "recording (15s)\n");

        let mut out = Vec::new();
        print_response(&mut out, &Response::Recording { active: true, elapsed_secs: None, path: None }).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "recording\n");

        let mut out = Vec::new();
        print_response(
            &mut out,
            &Response::Recording { active: false, elapsed_secs: None, path: Some("/tmp/out.mp4".into()) },
        )
        .unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "/tmp/out.mp4\n");

        let mut out = Vec::new();
        print_response(&mut out, &Response::Recording { active: false, elapsed_secs: None, path: None }).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "stopped\n");
    }

    #[test]
    fn usage_lists_share_and_parses_share_subcommands() {
        assert!(USAGE.contains("\n    share [start|stop [ID]|status] "));
        let start = Request::ScreenShareStart { app_id: None, multiple: true, cursor: None, restore: None };
        assert_eq!(parse(&["share"]), start);
        assert_eq!(parse(&["share", "start"]), start);
        assert_eq!(answer_timeout(&parse(&["share", "start"])), PICK_TIMEOUT, "someone picks what to share");
        assert_eq!(answer_timeout(&parse(&["share", "stop"])), IO_TIMEOUT);
        assert_eq!(parse(&["share", "stop"]), Request::ScreenShareStop { stream_id: None });
        assert_eq!(parse(&["share", "stop", "42"]), Request::ScreenShareStop { stream_id: Some(42) });
        assert_eq!(parse(&["share", "status"]), Request::ScreenShareStatus);
        assert!(parse_args(&words(&["share", "invalid"])).is_err());
    }

    #[test]
    fn screen_share_responses_and_events_format_correctly() {
        let stream = glide_ipc::ShareStreamInfo {
            stream_id: 1,
            node_id: 100,
            source_kind: glide_ipc::ShareSourceKind::Window,
            width: 1920,
            height: 1080,
            window_count: 1,
            app_id: Some("org.mozilla.firefox".into()),
        };

        let mut out = Vec::new();
        print_response(&mut out, &Response::ScreenShareStarted(stream.clone())).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("started stream 1"));
        assert!(text.contains("1920x1080"));
        assert!(text.contains("org.mozilla.firefox"));

        let mut out = Vec::new();
        print_response(&mut out, &Response::ScreenShareStatus { streams: vec![stream] }).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("STREAM_ID"));
        assert!(text.contains("1920x1080"));
        assert!(text.contains("org.mozilla.firefox"));

        let mut out = Vec::new();
        print_response(&mut out, &Response::ScreenShareStatus { streams: vec![] }).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "no active screen share streams\n");

        let active_event = Event::ScreenShareStateChanged {
            stream_id: 5,
            active: true,
            source_kind: Some(glide_ipc::ShareSourceKind::Screen),
            app_id: Some("discord".into()),
        };
        assert_eq!(format_event(&active_event), "screen share started: stream 5 (Screen) by discord");

        let stopped_event =
            Event::ScreenShareStateChanged { stream_id: 5, active: false, source_kind: None, app_id: None };
        assert_eq!(format_event(&stopped_event), "screen share stopped: stream 5");
    }
}
