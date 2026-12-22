use anyhow::{bail, ensure, Context, Result};
use astlynx::{batch, route, Ledger};
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, PermissionsExt},
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};
mod output;
mod rename_response;
mod request;
mod token_budget;

/// Stack of a request thread. Only touched pages cost memory.
const STACK: usize = 64 << 20;
const OPS:&str="batch expand languages index status verify clean compact doctor symbols definitions references types implementations imports callers callees impact diagnostics diff review tests path explain inspect effects purity determinism idempotence transactions invariants dependency lsp edit rename decline apply route find";
fn home() -> Result<PathBuf> {
    let p =
        if let Some(path) = env::var_os("ASTLYNX_HOME").or_else(|| env::var_os("SEMLEDGER_HOME")) {
            PathBuf::from(path)
        } else {
            let home = PathBuf::from(env::var_os("HOME").context("set HOME or ASTLYNX_HOME")?);
            let current = home.join(".astlynx");
            let legacy = home.join(".semledger");
            if !current.try_exists()? && legacy.try_exists()? {
                legacy
            } else {
                current
            }
        };
    ensure!(p.is_absolute(), "absolute ASTLYNX_HOME required");
    // Concurrent first clients must never observe a public directory
    // between creation and chmod while another client starts the daemon.
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&p)?;
    ensure!(p.symlink_metadata()?.is_dir(), "unsafe data directory");
    if p.metadata()?.permissions().mode() & 0o077 != 0 {
        ensure!(
            p.read_dir()?.next().is_none() || p.metadata()?.permissions().mode() & 0o077 == 0,
            "use a private directory with mode 0700"
        );
        fs::set_permissions(&p, fs::Permissions::from_mode(0o700))?;
    }
    Ok(p)
}
fn serve(dir: PathBuf) -> Result<()> {
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lock"))?;
    fs2::FileExt::try_lock_exclusive(&lock)?;
    let path = dir.join("sock");
    let _ = fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    let ledger = Arc::new(Ledger::new(dir));
    let active = Arc::new(AtomicUsize::new(0));
    let workers = env::var("ASTLYNX_WORKERS")
        .or_else(|_| env::var("SEMLEDGER_WORKERS"))
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(6usize)
        .clamp(1, 32);
    for conn in listener.incoming() {
        let mut stream = conn?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        let mut line = String::new();
        if BufReader::new(&stream)
            .take(1024 * 1024)
            .read_line(&mut line)
            .is_err()
            || !line.ends_with('\n')
        {
            continue;
        }
        let Ok(q) = request::parse(line.as_bytes()) else {
            continue;
        };
        if q["op"] == "stop" {
            while active.load(Ordering::Acquire) > 0 {
                thread::sleep(Duration::from_millis(10))
            }
            fs::remove_file(&path)?;
            // A client may launch a replacement as soon as it sees the
            // reply. Release the singleton lock before acknowledging stop.
            drop(ledger);
            drop(listener);
            drop(lock);
            writeln!(stream, "{}", json!({"ok":{"stopped":true}}))?;
            return Ok(());
        }
        while active.load(Ordering::Acquire) >= workers {
            thread::sleep(Duration::from_millis(5))
        }
        let ledger = ledger.clone();
        let count = active.clone();
        count.fetch_add(1, Ordering::AcqRel);
        // Deeply nested sources need more than the default stack.
        let worker = thread::Builder::new().stack_size(STACK);
        worker.spawn(move || {
            let result = match ledger.query(&q) {
                Ok(v) => json!({"ok":v}),
                Err(e) => json!({"error":format!("{e:#}")}),
            };
            let _ = writeln!(stream, "{result}");
            drop(ledger);
            count.fetch_sub(1, Ordering::Release);
        })?;
    }
    Ok(())
}
/// Exit code if the daemon ended before it replied. The request itself says
/// nothing about it, so a caller can tell it apart from a failed query.
const LOST: u8 = 69;

#[derive(Debug)]
struct Lost;
impl std::fmt::Display for Lost {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("the daemon ended before it replied; it starts again with the next command")
    }
}
impl std::error::Error for Lost {}

fn call(home: &Path, q: Value) -> Result<Value> {
    // A replacement must reach the daemon to revoke its predecessor before
    // request validation. The daemon checks handles for every operation.
    if q["hybrid"] != true {
        astlynx::handles::validate(&q)?;
    }
    if matches!(q["op"].as_str(), Some("batch" | "edit")) {
        ensure!(
            serde_json::to_vec(&q)?.len() < 1024 * 1024,
            "request exceeds transport limit"
        );
    }
    let socket = home.join("sock");
    let mut conn = match UnixStream::connect(&socket) {
        Ok(s) => s,
        Err(_) => {
            if q["op"] == "stop" {
                return Ok(json!({"stopped":false}));
            }
            // A launcher may pass extra open pipes. Keeping one in the
            // long-lived daemon prevents other clients from observing EOF.
            // This CLI is single threaded before spawning the daemon.
            for entry in fs::read_dir("/dev/fd")? {
                if let Ok(fd) = entry?.file_name().to_string_lossy().parse::<i32>() {
                    if fd > 2 {
                        // Only affect inheritance across exec. The parent
                        // retains ownership of every open descriptor.
                        unsafe {
                            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                        }
                    }
                }
            }
            Command::new(env::current_exe()?)
                .arg("serve")
                .current_dir(home)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn()?;
            let mut retries = 0;
            loop {
                thread::sleep(Duration::from_millis(20));
                if let Ok(conn) = UnixStream::connect(&socket) {
                    break conn;
                }
                retries += 1;
                ensure!(retries < 150, "cannot connect, try astlynx serve")
            }
        }
    };
    let mut buf = String::new();
    let sent = writeln!(conn, "{q}").and_then(|()| BufReader::new(conn).read_line(&mut buf));
    if sent.is_err() || !buf.ends_with('\n') {
        bail!(Lost);
    }
    let resp: Value = serde_json::from_str(&buf)?;
    if let Some(msg) = resp["error"].as_str() {
        bail!("{msg}")
    }
    ensure!(
        q["cross_check"] != true || resp["ok"]["cross_check"].is_object(),
        "daemon did not return a cross-check, run astlynx stop and retry"
    );
    ensure!(
        q.get("hybrid").is_none() || resp["ok"]["hybrid"] == true,
        "hybrid workflow unavailable; restart Astlynx after upgrading"
    );
    if q["op"] == "edit" {
        if q["hybrid"] == true {
            return rename_response::checked(home, &q, resp);
        }
        ensure!(
            resp["ok"]["edits"] == q["edits"] && resp["ok"]["token"].is_string(),
            "daemon did not confirm the requested edits; restart Astlynx after upgrading"
        );
    }
    if matches!(q["op"].as_str(), Some("rename" | "apply")) {
        return rename_response::checked(home, &q, resp);
    }
    Ok(resp["ok"].clone())
}
fn mcp_output(home: &Path, mut q: Value) -> Result<String> {
    let view = output::View::parse(&mut q, false)?;
    let inspect_text =
        q["op"] == "inspect" && matches!(q["format"].as_str(), Some("text" | "agent"));
    let trace_text = matches!(q["op"].as_str(), Some("path" | "explain")) && q["format"] == "text";
    let route_text = q["op"] == "route" && q["format"] == "text";
    let rename_text =
        matches!(q["op"].as_str(), Some("rename" | "apply" | "edit")) && q["format"] == "text";
    let v = call(home, q)?;
    if inspect_text {
        return Ok(astlynx::inspect::render(&v));
    }
    if rename_text {
        return Ok(astlynx::render_rename(&v));
    }
    if route_text {
        return Ok(route::render(&v));
    }
    if trace_text {
        return Ok(render_trace(&v));
    }
    Ok(match view {
        Some(view) => view.render(v),
        None => v.to_string(),
    })
}
fn mcp(home: &Path) -> Result<()> {
    let mut input = io::stdin().lock();
    loop {
        // Never interpret a prefix of an oversized request as a valid apply.
        let mut line = Vec::new();
        const MAX_FRAME: u64 = 1024 * 1024;
        if input
            .by_ref()
            .take(MAX_FRAME + 1)
            .read_until(b'\n', &mut line)?
            == 0
        {
            break;
        }
        if line.len() as u64 > MAX_FRAME {
            if !line.ends_with(b"\n") {
                input.skip_until(b'\n')?;
            }
            println!(
                "{}",
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"request exceeds 1 MiB"}})
            );
            continue;
        }
        let Ok(req) = request::parse(&line) else {
            println!(
                "{}",
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"parse error"}})
            );
            continue;
        };
        if req.get("id").is_none() {
            continue;
        }
        let mut reply = json!({"jsonrpc":"2.0","id":req["id"]});
        reply["result"] = match req["method"].as_str().unwrap_or("") {
            "initialize" => {
                json!({"protocolVersion":req["params"]["protocolVersion"].as_str().filter(|v|matches!(*v,"2024-11-05"|"2025-03-26"|"2025-06-18"|"2025-11-25")).unwrap_or("2025-06-18"),"capabilities":{"tools":{}},"serverInfo":{"name":"astlynx","version":env!("CARGO_PKG_VERSION")}})
            }
            "ping" => json!({}),
            "tools/list" => {
                let mut tools = json!({"tools":[{
                    "name":"astlynx",
                    "description":"Local code queries. Always supply absolute root. Use inspect for symbol behavior, with an optional intent or select array. Use format agent for a compact card. Batch runs read-only parser queries on one generation. Watch opts into potentially stale parser reads for up to five seconds. Compact rewrites the shared database for all roots. Optional file selects a definition for definitions, effects and property queries. Use name for symbol queries. For Git changes use diff or review, or set changed=true on impact, effects or tests. Optional base defaults to HEAD. Path takes source name and either target or to_effect. Path and explain accept file for source scope and format text for readable output. Dependency: module, exported name, optional importer file and require flag. LSP: file, method, 1-based line and UTF-16 column. To rename any number of sites, call op rename with name and new_name (optional declaration file, no coordinates needed). Review all edits, residuals and warnings. Only after approval call op apply with the same root and token. It writes and checks every changed file automatically. Outcome verified confirms plan bytes only. Positional previews also accept file/line/column instead of name.",
                    "inputSchema":{"type":"object","required":["root","op"],"properties":{
                        "root":{"type":"string"},
                        "op":{"type":"string","enum":OPS.split_whitespace().collect::<Vec<_>>()},
                        "watch":{"type":"boolean"},
                        "queries":{
                            "type":"array","minItems":1,"maxItems":batch::MAX_QUERIES,
                            "items":{"type":"object","required":["op"],"additionalProperties":false,
                                "properties":{"op":{"type":"string","enum":batch::READS.iter().chain(&["inspect"]).collect::<Vec<_>>()},
                                    "name":{"type":"string"},"file":{"type":"string"},
                                    "limit":{"type":"integer","minimum":1,"maximum":500},
                                    "owner":{"type":"string"},"line":{"type":"integer"},"column":{"type":"integer"},
                                    "intent":{"type":"string"},"select":{"type":"array","items":{"type":"string"}}}}
                        },
                        "file":{"type":"string"},"module":{"type":"string"},"require":{"type":"boolean"},
                        "method":{"type":"string"},"provider":{"type":"string"},"name":{"type":"string"},
                        "target":{"type":"string"},"to_effect":{"type":"string"},"format":{"type":"string","enum":["json","text","agent"],"description":"Agent groups parser items, find and route by file (expand for one rank). Rename and apply show every edit grouped by file, without budgets or expansion."},"base":{"type":"string"},"changed":{"type":"boolean"},"new_name":{"type":"string"},"token":{"type":"string"},
                        "line":{"type":"integer"},"column":{"type":"integer"}
                    }}
                }]});
                output::extend_schema(&mut tools["tools"][0]["inputSchema"]["properties"]);
                let fields = &mut tools["tools"][0]["inputSchema"]["properties"];
                fields["edits"] = json!({
                    "type":"array","minItems":1,"maxItems":astlynx::MAX_EDITS,
                    "description":"For op edit only. Preview one consistent old/new identifier pair at explicit sites in indexed files. Review before calling apply with the token.",
                    "items":{"type":"object","additionalProperties":false,
                        "required":["file","line","column","old","new"],
                        "properties":{
                            "file":{"type":"string","description":"Project-relative file"},
                            "line":{"type":"integer","minimum":1},
                            "column":{"type":"integer","minimum":1,"description":"1-based UTF-16 column before any edits"},
                            "old":{"type":"string"},"new":{"type":"string"}
                        }}
                });
                fields["hybrid"] = json!({"type":"boolean","const":true,"description":"Start with rename by name. Optionally inspect references with cross_check, decline or preview explicit sites with edit. Use hybrid=true on rename, decline and edit. Each replaces the current hybrid plan for this root. Only apply the latest reviewed token."});
                fields["preview"] = json!({"type":"boolean","const":true,"description":"Optional for edit and rename by name. Both always preview. Use op apply with the reviewed token to write."});
                fields["token"]["description"] = json!("Only for apply. Use the exact token from an approved edit or rename preview in this root.");
                fields["task"] = json!({"type":"string","enum":route::TASKS,"description":"Required with name for find or route. Find returns definitions, call sites and evidence in one read. Rename discovery is read-only. Only route supports verify_lsp here."});
                fields["cross_check"] = json!({"type":"boolean","description":"Compare callers, references or impact with bounded exact text matches in indexed sources. No language server unless verify_lsp is true."});
                fields["reuse_lsp"] = json!({"type":"boolean","description":"Opt into short-lived server reuse for lsp, rename previews or verify_lsp. Diagnostics stay cold. Does not enable verification or apply edits."});
                fields["verify_lsp"] = json!({"type":"boolean","description":"Request a language server definition for one ambiguous call in callers, callees or impact, or one ambiguous reference with cross_check."});
                fields["file"]["description"]=json!("Select the declaration file for callers, callees, impact and find, or the source or importer for other queries.");
                astlynx::context::extend_schema(fields);
                astlynx::handles::extend_schema(fields);
                astlynx::inspect::schema(fields);
                tools
            }
            "tools/call" if req["params"]["name"] == "astlynx" => {
                let args = &req["params"]["arguments"];
                let (failed, msg) = if !OPS.split_whitespace().any(|op| args["op"] == op) {
                    (true, "invalid operation".into())
                } else {
                    match mcp_output(home, args.clone()) {
                        Ok(msg) => (false, msg),
                        Err(e) => (true, e.to_string()),
                    }
                };
                json!({"isError":failed,"content":[{"type":"text","text":msg}]})
            }
            _ => {
                reply["error"] = json!({"code":-32601,"message":"method not found"});
                println!("{reply}");
                continue;
            }
        };
        println!("{reply}");
    }
    Ok(())
}
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e:?}");
            ExitCode::from(if e.is::<Lost>() { LOST } else { 1 })
        }
    }
}
fn run() -> Result<()> {
    let mut args = env::args().skip(1);
    let op = args.next().unwrap_or_default();
    if matches!(op.as_str(), "--version" | "-V") {
        println!("astlynx {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if matches!(op.as_str(), "" | "--help" | "help" | "-h") {
        println!("astlynx --version\nastlynx OP ROOT [NAME] [--json] [--limit N] [--watch]\nastlynx batch ROOT JSON_ARRAY|- [--watch]\nastlynx diff|review ROOT [--base REF]\nastlynx impact|effects|tests ROOT --changed [--base REF]\nastlynx path ROOT SOURCE (TARGET | --to-effect KIND) [--from FILE]\nastlynx explain ROOT SYMBOL [--from FILE]\nastlynx effects ROOT NAME [--from FILE]\nastlynx dependency ROOT MODULE NAME [--from FILE] [--require]\nastlynx lsp ROOT FILE LINE COLUMN METHOD [--provider CMD] [--reuse-lsp]\nRename by symbol (any edit count, no coordinate lookup):\nastlynx rename ROOT NAME NEW_NAME --preview [--from FILE] [--reuse-lsp] [--json]\nReview all sites and warnings. Only after approval:\nastlynx rename ROOT --apply TOKEN [--json]  (automatically verifies all written files)\nastlynx rename ROOT FILE LINE COLUMN NEW_NAME [--reuse-lsp]\nastlynx apply ROOT TOKEN\n{OPS}\nastlynx install DIR | ARCHIVE | npm:PACKAGE[@VERSION] | crate:NAME@VERSION\nastlynx language list | check SOURCE | remove ID | restore ID\nastlynx model list | check SOURCE | install SOURCE | remove ID\nService: serve | stop | mcp");
        println!("Hybrid: add --hybrid to symbol rename and edit previews. Inspect references --cross-check. astlynx decline ROOT --hybrid revokes the latest plan.");
        println!("astlynx edit ROOT JSON_ARRAY|- [--preview] [--json] (preview only, each site requires file, line, UTF-16 column, old, new)");
        println!("astlynx find ROOT NAME --task locate|references|impact|rename [--from FILE] [--budget N] [--max-tokens N]");
        println!("astlynx route ROOT NAME --task locate|references|impact|rename [--verify-lsp]");
        println!("astlynx inspect ROOT NAME|OWNER.NAME [--from FILE [--line N [--column N]]] [--intent TASK | --select FIELD,...] [--save-result] [--verify-lsp] [--limit N]");
        println!("astlynx inspect ROOT --compare HANDLE [NAME --from FILE --line N] (saved card against the current source)");
        println!("{}", output::HELP);
        println!(
            "astlynx callers|references|impact|effects ROOT NAME [--context auto|0..{}] [--budget N]",
            astlynx::context::MAX_LINES
        );
        println!(
            "astlynx callers|references|impact ROOT NAME --cross-check [--verify-lsp] [--budget N]"
        );
        println!("astlynx callers|callees|impact ROOT NAME [--from FILE] [--verify-lsp]");
        println!("astlynx impact ROOT NAME [--depth 1..32] [--scope DIR] (direct callers = 1)");
        println!("{}", token_budget::HELP);
        println!("{}", astlynx::handles::HELP);
        return Ok(());
    }
    let dir = home()?;
    if matches!(op.as_str(), "install" | "language" | "model") {
        let action = if op == "install" {
            "install".into()
        } else {
            args.next().unwrap_or_else(|| "list".into())
        };
        let spec = args.next().unwrap_or_default();
        let manage = if op == "model" {
            astlynx::languages::manage_model
        } else {
            astlynx::languages::manage
        };
        println!("{}", manage(&dir, &action, &spec)?);
        return Ok(());
    }
    match op.as_str() {
        "serve" => return serve(dir),
        "mcp" => return mcp(&dir),
        "stop" => {
            println!("{}", call(&dir, json!({"op":"stop"}))?);
            return Ok(());
        }
        _ => {}
    }
    let input_root = PathBuf::from(args.next().context("project root required")?);
    let root = input_root.canonicalize()?;
    let mut q = json!({"op":op,"root":root});
    let mut as_json = false;
    let mut values = vec![];
    while let Some(a) = args.next() {
        match a.as_str() {
            "--task" if matches!(op.as_str(), "route" | "find") => {
                ensure!(q.get("task").is_none(), "expected one --task");
                q["task"] = json!(args.next().context("task required")?);
            }
            "--select" if op == "inspect" => {
                ensure!(q.get("select").is_none(), "duplicate --select");
                let fields = args.next().context("fields required")?;
                q["select"] = json!(fields.split(',').map(str::trim).collect::<Vec<_>>());
            }
            "--intent" if op == "inspect" => {
                ensure!(q.get("intent").is_none(), "duplicate --intent");
                q["intent"] = json!(args.next().context("intent required")?);
            }
            "--owner" | "--compare" if op == "inspect" => {
                ensure!(q.get(&a[2..]).is_none(), "duplicate {a}");
                q[&a[2..]] = json!(args.next().with_context(|| a.clone())?);
            }
            "--line" | "--column" if op == "inspect" => {
                q[&a[2..]] = json!(args.next().with_context(|| a.clone())?.parse::<u64>()?);
            }
            "--save-result" => q["save_result"] = json!(true),
            "--handle" => {
                ensure!(q.get("handle").is_none(), "expected one --handle");
                q["handle"] = json!(args.next().context("result handle required")?);
            }
            "--item" => {
                ensure!(q.get("item").is_none(), "expected one --item");
                q["item"] = json!(args
                    .next()
                    .context("item number required")?
                    .parse::<u64>()?);
            }
            "--base" => q["base"] = json!(args.next().context("base revision")?),
            "--changed" => q["changed"] = json!(true),
            "--json" => as_json = true,
            "--format" => {
                ensure!(q.get("format").is_none(), "expected one --format");
                ensure!(
                    args.next().as_deref() == Some("agent"),
                    "expected --format agent"
                );
                q["format"] = json!("agent");
            }
            "--watch" => q["watch"] = json!(true),
            "--hybrid" => {
                ensure!(q.get("hybrid").is_none(), "expected one --hybrid");
                q["hybrid"] = json!(true);
            }
            "--preview" if matches!(op.as_str(), "rename" | "edit") => {
                ensure!(q.get("preview").is_none(), "expected one --preview");
                q["preview"] = json!(true);
            }
            "--apply" if op == "rename" => {
                ensure!(q.get("token").is_none(), "expected one --apply");
                q["token"] = json!(args.next().context("approval token required")?);
            }
            "--from" => {
                ensure!(
                    op != "rename" || q.get("file").is_none(),
                    "expected one --from"
                );
                q["file"] = json!(args.next().context("source or importer path")?);
            }
            "--to-effect" => {
                ensure!(
                    op == "path" && q.get("to_effect").is_none(),
                    "expected one --to-effect on path"
                );
                q["to_effect"] = json!(args.next().context("effect kind required")?);
            }
            "--require" => q["require"] = json!(true),
            "--limit" => q["limit"] = json!(args.next().context("limit")?.parse::<u64>()?),
            "--max-tokens" => {
                q["max_tokens"] = json!(args.next().context("--max-tokens")?.parse::<u64>()?)
            }
            "--provider" => q["provider"] = json!(args.next().context("command")?),
            "--cross-check" => q["cross_check"] = json!(true),
            "--reuse-lsp" => q["reuse_lsp"] = json!(true),
            "--verify-lsp" => q["verify_lsp"] = json!(true),
            "--summary" | "--exclude-tests" => q[a[2..].replace('-', "_")] = json!(true),
            "--context" => {
                let value = args.next().context("context")?;
                q["context"] = if value == "auto" {
                    json!(value)
                } else {
                    json!(value.parse::<u64>()?)
                };
            }
            "--budget" | "--depth" | "--expand" => {
                q[&a[2..]] = json!(args.next().with_context(|| a.clone())?.parse::<u64>()?)
            }
            "--scope" => q["scope"] = json!(args.next().context("scope directory")?),
            "--only" | "--confidence" => {
                q[&a[2..]] = json!(args.next().with_context(|| a.clone())?)
            }
            _ => values.push(a),
        }
    }
    if q["save_result"] == true || q.get("handle").is_some() || op == "expand" {
        ensure!(
            input_root.is_absolute(),
            "absolute project directory required for result handles"
        );
        if q["save_result"] == true {
            ensure!(values.len() <= 1, "expected at most one name");
        }
    }
    let rename_text = op == "edit"
        || op == "rename"
            && (q["preview"] == true || q.get("handle").is_some() || q.get("token").is_some());
    match op.as_str() {
        "expand" => {
            ensure!(
                q.get("handle").is_none() && (1..=2).contains(&values.len()),
                "expected expand ROOT HANDLE [N]"
            );
            q["handle"] = json!(values[0]);
            if let Some(item) = values.get(1) {
                ensure!(q.get("item").is_none(), "expected one item");
                q["item"] = json!(item.parse::<u64>()?);
            }
        }
        "impact" | "inspect" if q.get("handle").is_some() => ensure!(
            values.is_empty(),
            "expected {op} ROOT --handle HANDLE [--item N]"
        ),
        "rename" if q.get("handle").is_some() => {
            ensure!(
                values.len() == 1,
                "expected rename ROOT --handle HANDLE [--item N] NEW_NAME"
            );
            q["new_name"] = json!(values[0]);
        }
        "inspect" if q.get("compare").is_some() && values.is_empty() => {}
        "route" | "find" | "inspect" => {
            ensure!(values.len() == 1, "expected {op} ROOT NAME --task TASK");
            q["name"] = json!(values[0]);
        }
        "batch" | "edit" => {
            ensure!(values.len() == 1, "expected JSON array or - for stdin");
            let mut raw = values.pop().unwrap();
            if raw == "-" {
                raw.clear();
                io::stdin()
                    .take(batch::MAX_INPUT as u64 + 1)
                    .read_to_string(&mut raw)?;
            }
            ensure!(raw.len() <= batch::MAX_INPUT, "{op} exceeds 128 KiB");
            let field = if op == "edit" { "edits" } else { "queries" };
            q[field] =
                request::parse(raw.as_bytes()).with_context(|| format!("invalid {op} JSON"))?;
        }
        "path" | "explain" => {
            let symbol_target = op == "path" && q.get("to_effect").is_none();
            ensure!(
                values.len() == if symbol_target { 2 } else { 1 },
                "expected path SOURCE (TARGET | --to-effect KIND) or explain SYMBOL"
            );
            q["name"] = json!(values[0]);
            if symbol_target {
                q["target"] = json!(values[1]);
            }
        }
        "dependency" => {
            ensure!(values.len() == 2, "expected MODULE NAME");
            q["module"] = json!(values[0]);
            q["name"] = json!(values[1]);
        }
        "rename" if q.get("token").is_some() => {
            ensure!(
                values.is_empty()
                    && q.as_object()
                        .unwrap()
                        .keys()
                        .all(|k| matches!(k.as_str(), "op" | "root" | "token" | "format")),
                "expected rename ROOT --apply TOKEN"
            );
            q["op"] = json!("apply");
        }
        "rename" if q["preview"] == true => {
            ensure!(
                values.len() == 2,
                "expected rename ROOT NAME NEW_NAME --preview [--from FILE]"
            );
            q["name"] = json!(values[0]);
            q["new_name"] = json!(values[1]);
        }
        "lsp" | "rename" => {
            ensure!(
                op != "rename" || q.get("file").is_none(),
                "--from requires --preview"
            );
            ensure!(
                values.len() == 4,
                "expected FILE LINE COLUMN METHOD/NEW_NAME"
            );
            q["file"] = json!(values[0]);
            q["line"] = json!(values[1].parse::<usize>()?);
            q["column"] = json!(values[2].parse::<usize>()?);
            q[if op == "rename" { "new_name" } else { "method" }] = json!(values[3]);
        }
        "decline" => ensure!(
            values.is_empty() && q["hybrid"] == true,
            "expected decline ROOT --hybrid"
        ),
        "apply" => {
            ensure!(values.len() == 1, "expected apply ROOT TOKEN");
            q["token"] = json!(values[0]);
        }
        _ => q["name"] = json!(values.first().cloned().unwrap_or_default()),
    }
    ensure!(
        !as_json || q.get("format").is_none(),
        "--json conflicts with --format agent"
    );
    let view = output::View::parse(&mut q, !as_json)?;
    let v = call(&dir, q)?;
    if let Some(view) = view {
        println!("{}", view.render(v));
        return Ok(());
    }
    if !as_json {
        if rename_text {
            println!("{}", astlynx::render_rename(&v));
            return Ok(());
        }
        if op == "inspect" {
            println!("{}", astlynx::inspect::render(&v));
            return Ok(());
        }
        if op == "route" {
            println!("{}", route::render(&v));
            return Ok(());
        }
        if v.get("base_commit").is_some() {
            print_changes(&v);
            return Ok(());
        }
        if matches!(op.as_str(), "path" | "explain") {
            println!("{}", render_trace(&v));
            return Ok(());
        }
        if let Some(rows) = v["items"].as_array() {
            println!("inferred · syntax candidates");
            for (index, r) in rows.iter().enumerate() {
                print!("{}", output::items::impact_label(r, index + 1));
                if let Some(reason) = r["match"].as_str() {
                    print!("[{reason}] ");
                }
                println!(
                    "{}:{}:{} {} {} {}",
                    r["path"].as_str().unwrap(),
                    r["line"],
                    r["column"],
                    r["name"].as_str().unwrap(),
                    r["owner"].as_str().unwrap(),
                    r["detail"].as_str().unwrap()
                );
                if let Some(check) = r.get("verification") {
                    println!("  LSP {check}");
                }
            }
            if let Some(partial) = v["partial_extraction"].as_array().filter(|v| !v.is_empty()) {
                println!(
                    "Partial extraction at {} sites in this page. See --json for locations.",
                    partial.len()
                );
            }
            if v["truncated"] == true {
                println!("... truncated")
            }
            if v.get("skipped").is_some() {
                println!("skipped {}", v["skipped"])
            }
            return Ok(());
        }
    }
    println!("{v}");
    Ok(())
}

fn print_changes(v: &Value) {
    println!(
        "{} against {} · inferred",
        v["view"].as_str().unwrap(),
        v["base_commit"].as_str().unwrap()
    );
    if let Some(summary) = v.get("summary") {
        println!(
            "Symbols {}, with new effects {} · caller sites {} · candidate tests {}",
            summary["changed_symbols"],
            summary["symbols_with_new_effects"],
            summary["caller_sites"],
            summary["candidate_tests"]
        );
    }
    for file in v["files"].as_array().unwrap() {
        print!("{} ", file["status"].as_str().unwrap());
        if let Some(prev) = file["previous_path"].as_str() {
            print!("{prev:?} -> ");
        }
        println!("{}", file["path"]);
    }
    for symbol in v["symbols"].as_array().into_iter().flatten() {
        let site = if symbol["after"].is_null() {
            &symbol["before"]
        } else {
            &symbol["after"]
        };
        println!(
            "{} {} at {}:{}",
            symbol["status"].as_str().unwrap(),
            symbol["name"],
            site["path"],
            site["line"]
        );
        if let Some(sides) = symbol["incomplete_effects"]
            .as_array()
            .filter(|v| !v.is_empty())
        {
            println!("  Incomplete effect trace {}. Changes in detected effects may reflect unresolved calls.", json!(sides));
        }
        for key in [
            "added_calls",
            "removed_calls",
            "added_effects",
            "removed_effects",
        ] {
            if symbol[key].as_array().is_some_and(|a| !a.is_empty()) {
                println!("  {key} {}", symbol[key]);
            }
        }
    }
    for hit in v["callers"].as_array().into_iter().flatten() {
        let site = &hit["site"];
        println!(
            "caller ({}) {}:{} {} -> {}",
            hit["side"].as_str().unwrap(),
            site["path"],
            site["line"],
            site["owner"],
            site["detail"]
        );
    }
    for test in v["tests"].as_array().into_iter().flatten() {
        println!("candidate test {} {}", test["path"], test["owner"]);
    }
    for reason in v["unknown"].as_array().unwrap() {
        println!("unknown {reason}");
    }
    if v["truncated"] == true {
        println!("... truncated");
    }
    println!("{}", v["scope"].as_str().unwrap());
}

fn render_trace(v: &Value) -> String {
    fn field<'a>(v: &'a Value, key: &str) -> &'a str {
        v[key].as_str().unwrap_or("?")
    }
    fn location(v: &Value) -> String {
        format!("{}:{}:{}", field(v, "path"), v["line"], v["column"])
    }
    fn step(s: &Value) -> String {
        let mut line = format!("{} {}", location(s), field(s, "via"));
        for key in ["scope", "condition", "timing"] {
            if let Some(value) = s.get(key) {
                line.push_str(&format!(" {key}={value}"))
            }
        }
        if let Some(d) = s.get("definition") {
            line.push_str(&format!(" -> {} {}", field(d, "name"), location(d)));
        }
        line
    }
    let mut lines = vec![field(v, "name").to_owned()];
    if !v["source"].is_null() {
        lines[0].push_str(&format!(" {}", location(&v["source"])));
    }
    if v["source"].is_null() {
        lines.push("Unresolved source. Check definitions and select a file with --from.".into());
    }
    if let Some(goal) = v.get("target").or_else(|| v.get("to_effect")) {
        let status = if v["status"] == "found" {
            "inferred path"
        } else {
            "no known path"
        };
        lines.push(format!("{status} to {}", goal.as_str().unwrap_or("?")));
    }
    if v["callees"].as_array().is_some_and(|rows| !rows.is_empty()) {
        lines.push("Inferred direct callees".into());
    }
    for key in ["chain", "callees"] {
        for s in v[key].as_array().into_iter().flatten() {
            lines.push(format!("  {}", step(s)));
        }
    }
    for event in v
        .get("effect")
        .into_iter()
        .chain(v["effects"].as_array().into_iter().flatten())
        .chain(v["boundaries"].as_array().into_iter().flatten())
    {
        let mut line = format!(
            "{} {} ({})",
            field(event, "evidence"),
            field(event, "kind"),
            field(event, "reason")
        );
        if let Some(site) = event.get("site").filter(|s| !s.is_null()) {
            line.push_str(&format!(" {}", location(site)));
        }
        for s in event["chain"].as_array().into_iter().flatten() {
            line.push_str(&format!(" -> {}", step(s)));
        }
        lines.push(line);
    }
    for (property, item) in v["properties"].as_object().into_iter().flatten() {
        if let Some(risk) = item["risk"].as_str() {
            let conflict = if item["possible_conflict"] == true {
                " · possible contract conflict"
            } else {
                ""
            };
            lines.push(format!("{property} · {risk}{conflict}"));
        }
    }
    if v["incomplete"] == true {
        lines.push("Incomplete analysis".into());
    }
    if v["truncated"] == true {
        lines.push("Traversal truncated".into());
    }
    if v["output_limited"] == true {
        lines.push("Output limited. Increase --limit for more evidence.".into());
    }
    if let Some(skipped) = v.get("skipped") {
        lines.push(format!("Skipped {skipped}"));
    }
    lines.push(field(v, "scope").to_owned());
    lines.join("\n")
}
