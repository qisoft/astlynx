use crate::*;
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::{mpsc, Mutex},
    time::{Duration, Instant},
};
use url::Url;
static SLOT: Mutex<()> = Mutex::new(());
#[derive(serde::Deserialize, serde::Serialize, Clone)]
pub struct Provider {
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default)]
    pub options: Value,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub version_pointer: String,
    #[serde(default)]
    pub tsserver: bool,
}
fn registry(home: &Path, modules: &[languages::Language]) -> Result<Vec<Provider>> {
    let mut list: Vec<Provider> = read_json(&home.join("providers.json"), vec![])?;
    for m in modules.iter().filter(|m| m.package.meta.id == m.id) {
        list.extend(m.package.providers.clone());
    }
    Ok(list)
}
fn located(p: &Provider) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|d| d.is_absolute())
        .map(|d| d.join(&p.command))
        .find(|x| x.is_file())
}
pub fn doctor(home: &Path, modules: &[languages::Language]) -> Result<Value> {
    Ok(json!(registry(home, modules)?
        .iter()
        .map(|p| json!({"provider":p,"path":located(p)}))
        .collect::<Vec<_>>()))
}
fn packet(reader: &mut impl BufRead) -> Result<Value> {
    let mut len = 0;
    loop {
        let mut line = String::new();
        ensure!(reader.read_line(&mut line)? > 0, "server closed stdout");
        if line.trim().is_empty() {
            break;
        }
        if let Some(v) = line.strip_prefix("Content-Length:") {
            len = v.trim().parse()?
        }
    }
    ensure!(len > 0 && len <= 16 * 1024 * 1024, "invalid LSP frame");
    let mut data = vec![0; len];
    reader.read_exact(&mut data)?;
    Ok(serde_json::from_slice(&data)?)
}
struct Client {
    child: Child,
    rx: mpsc::Receiver<Result<Value>>,
    stderr: mpsc::Receiver<&'static str>,
    memory: memory::Budget,
    uri: String,
    diagnostics: Option<Value>,
    deadline: Instant,
    peak: u64,
    reference_requests: usize,
}
impl Drop for Client {
    fn drop(&mut self) {
        // Each worker leads its own process group, including compiler helpers.
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
        let _ = self.child.wait();
    }
}
pub(crate) fn rss() -> u64 {
    let Ok(output) = Command::new("ps")
        .args(["-axo", "pid=,ppid=,rss="])
        .output()
    else {
        return 0;
    };
    let data = String::from_utf8_lossy(&output.stdout);
    let mut children = std::collections::HashMap::<u64, Vec<(u64, u64)>>::new();
    let mut sum = 0;
    for line in data.lines() {
        let mut nums = line
            .split_whitespace()
            .filter_map(|s| s.parse::<u64>().ok());
        if let (Some(pid), Some(parent), Some(size)) = (nums.next(), nums.next(), nums.next()) {
            if pid == std::process::id() as u64 {
                sum = size;
            }
            children.entry(parent).or_default().push((pid, size));
        }
    }
    let mut queue = vec![std::process::id() as u64];
    while let Some(p) = queue.pop() {
        for (pid, size) in children.remove(&p).unwrap_or_default() {
            sum += size;
            queue.push(pid)
        }
    }
    sum / 1024
}
impl Client {
    fn send(&mut self, v: Value) -> Result<()> {
        let data = v.to_string();
        let w = self.child.stdin.as_mut().unwrap();
        if let Err(error) =
            write!(w, "Content-Length: {}\r\n\r\n{}", data.len(), data).and_then(|_| w.flush())
        {
            if let Ok(signal) = self.stderr.recv_timeout(Duration::from_millis(100)) {
                return Err(self.memory.oom(signal, self.peak));
            }
            return Err(error.into());
        }
        Ok(())
    }
    fn receive(&mut self, id: i64, until: Instant) -> Result<Value> {
        let mut check = Instant::now();
        loop {
            if check <= Instant::now() {
                self.peak = self.peak.max(rss());
                self.memory.check(self.peak, "LSP")?;
                check = Instant::now() + Duration::from_millis(250);
            }
            if Instant::now() >= until && id == 0 {
                return Ok(Value::Null);
            }
            ensure!(Instant::now() < self.deadline, "server timed out");
            if let Ok(signal) = self.stderr.try_recv() {
                return Err(self.memory.oom(signal, self.peak));
            }
            let v = match self.rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Ok(v)) => v,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Ok(Err(e)) => {
                    // The stderr thread may still be draining a fatal message at EOF.
                    if let Ok(signal) = self.stderr.recv_timeout(Duration::from_millis(100)) {
                        return Err(self.memory.oom(signal, self.peak));
                    }
                    return Err(e.context("LSP stream ended"));
                }
                Err(_) => bail!("LSP reader stopped"),
            };
            if let Some(signal) = memory::notification(&v) {
                return Err(self.memory.oom(signal, self.peak));
            }
            if v.get("method").is_none() && v["id"] == id {
                ensure!(v.get("error").is_none(), "{}", v["error"]);
                return Ok(v["result"].clone());
            }
            if v["method"] == "textDocument/publishDiagnostics" && v["params"]["uri"] == self.uri {
                self.diagnostics = Some(v["params"]["diagnostics"].clone());
            }
            if v.get("id").is_some() && v.get("method").is_some() {
                let result = if v["method"] == "workspace/configuration" {
                    json!(vec![
                        Value::Null;
                        v["params"]["items"].as_array().map_or(0, Vec::len)
                    ])
                } else {
                    Value::Null
                };
                self.send(json!({"jsonrpc":"2.0","id":v["id"],"result":result}))?;
            }
        }
    }
    fn request(&mut self, id: i64, method: &str, params: Value) -> Result<Value> {
        for retry in 0..=4 {
            let seq = id * 10 + retry;
            self.send(json!({"jsonrpc":"2.0","id":seq,"method":method,"params":params}))?;
            if method == "textDocument/references" {
                self.reference_requests += 1;
            }
            match self.receive(seq, self.deadline) {
                Err(e) if retry < 4 && e.to_string().contains("-32801") => self.pause(1200)?,
                result => return result,
            }
        }
        unreachable!()
    }
    fn query_document(&mut self, method: &str, params: Value) -> Result<Value> {
        let request = format!("textDocument/{method}");
        for id in 3..=5 {
            let response = self.request(id, &request, params.clone())?;
            if id == 5 {
                return Ok(response);
            }
            if response.is_null() || response.as_array().is_some_and(Vec::is_empty) {
                self.pause(1200)?;
                continue;
            }
            // includeDeclaration can make a still-indexing server look ready.
            // Keep the first answer if this one optional probe fails or regresses.
            if method == "references" && reference_scope(&response, &self.uri) == "document_only" {
                self.deadline = self.deadline.min(Instant::now() + Duration::from_secs(4));
                let probe = self
                    .pause(1200)
                    .and_then(|_| self.request(id + 1, &request, params));
                match probe {
                    Ok(warm) if extends_references(&response, &warm) => return Ok(warm),
                    Err(error) if memory::exhausted_budget(&error) => return Err(error),
                    _ => {}
                }
            }
            return Ok(response);
        }
        unreachable!()
    }
    fn pause(&mut self, ms: u64) -> Result<()> {
        self.receive(0, Instant::now() + Duration::from_millis(ms))?;
        Ok(())
    }
}
pub fn run(
    home: &Path,
    root: &Path,
    q: &Value,
    modules: &[languages::Language],
    files: Option<usize>,
) -> Result<Value> {
    let _guard = SLOT
        .lock()
        .map_err(|_| anyhow::anyhow!("worker unavailable"))?;
    let path = root.join(strv(q, "file")).canonicalize()?;
    ensure!(path.starts_with(root) && path.is_file(), "invalid document");
    let ext = path.extension().and_then(|x| x.to_str()).unwrap_or("");
    let providers = registry(home, modules)?;
    let module = languages::find(modules, ext);
    let lang = module
        .map(|m| m.package.meta.id.as_str())
        .or_else(|| {
            providers
                .iter()
                .find(|p| p.extensions.iter().any(|v| v == ext))
                .map(|p| p.language.as_str())
        })
        .context("unsupported file")?;
    let document_id = module
        .map(|m| {
            m.package
                .meta
                .language_ids
                .get(ext)
                .map(String::as_str)
                .unwrap_or(&m.id)
        })
        .unwrap_or(lang);
    let memory = std::cell::LazyCell::new(|| {
        files
            .map(memory::Budget::for_files)
            .unwrap_or_else(|| memory::Budget::estimate(root, modules))
    });
    let mut errors = vec![];
    for p in providers.iter().filter(|p| {
        p.language == lang && (strv(q, "provider").is_empty() || q["provider"] == p.command)
    }) {
        let Some(cmd) = located(p) else {
            errors.push(format!("{} missing", p.command));
            continue;
        };
        match session(root, &path, document_id, q, (p, cmd), module, *memory) {
            Ok(v) => return Ok(v),
            Err(e) => errors.push(format!("{}: {e:#}", p.command)),
        }
    }
    if errors.is_empty() {
        errors.push(format!("no matching provider configured for {lang}"));
    }
    let mut unavailable = json!({"evidence":"unknown","unavailable":errors,"language":lang,"fallback":"use parser operations for syntax only"});
    if q["op"] == "lsp" && q["method"] == "references" {
        unavailable["completeness"] = json!("unknown");
    }
    Ok(unavailable)
}

fn open_document(
    root: &Path,
    path: &Path,
    lang: &str,
    p: &Provider,
    cmd: PathBuf,
    mut memory: memory::Budget,
) -> Result<(Client, Value, Option<String>)> {
    let uri = Url::from_file_path(path).unwrap().to_string();
    let base = Url::from_directory_path(root).unwrap().to_string();
    let mut options = if p.options.is_null() {
        json!({})
    } else {
        p.options.clone()
    };
    if p.tsserver {
        ensure!(options.is_object(), "expected an options object");
        crate::packages::configure_server(root, &cmd, &mut options)?;
        memory.configure_ts(
            &mut options,
            &std::env::var("NODE_OPTIONS").unwrap_or_default(),
        );
    }
    let package_version = cmd.canonicalize().ok().and_then(|path| {
        path.ancestors().skip(1).take(2).find_map(|dir| {
            let package: Value =
                serde_json::from_slice(&fs::read(dir.join("package.json")).ok()?).ok()?;
            package["version"].as_str().map(String::from)
        })
    });
    let mut child = Command::new(cmd)
        .current_dir(root)
        .args(&p.args)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let (tx, rx) = mpsc::sync_channel(64);
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    std::thread::spawn(move || loop {
        let frame = packet(&mut reader);
        let done = frame.is_err();
        if tx.send(frame).is_err() || done {
            break;
        }
    });
    let mut c = Client {
        stderr: memory::stderr(child.stderr.take().unwrap()),
        memory,
        child,
        rx,
        uri: uri.clone(),
        diagnostics: None,
        deadline: Instant::now() + Duration::from_secs(60),
        peak: 0,
        reference_requests: 0,
    };
    let init=c.request(1,"initialize",json!({"processId":std::process::id(),"rootUri":base,"workspaceFolders":[{"uri":base,"name":"project"}],"capabilities":{"general":{"positionEncodings":["utf-16"]},"workspace":{"configuration":true,"workspaceFolders":true},"textDocument":{"rename":{"prepareSupport":true},"publishDiagnostics":{},"hover":{"contentFormat":["plaintext"]}}},"initializationOptions":options}))?;
    let caps = &init["capabilities"];
    ensure!(
        caps["positionEncoding"]
            .as_str()
            .is_none_or(|x| x == "utf-16"),
        "unsupported encoding"
    );
    c.send(json!({"jsonrpc":"2.0","method":"initialized","params":{}}))?;
    let source = fs::read_to_string(path)?;
    c.send(json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":lang,"version":1,"text":source}}}))?;
    Ok((c, init, package_version))
}

fn initial_wait(module: Option<&languages::Language>) -> u64 {
    module
        .map(|m| m.package.meta.wait_ms)
        .filter(|ms| *ms > 0)
        .unwrap_or(150)
        .min(10000)
}

// A provider may vary URI spelling or add metadata between requests.
// Compare only normalized document identifiers and UTF-16 ranges.
fn document_uri(uri: &str) -> Option<Url> {
    let url = Url::parse(uri).ok()?;
    if url.scheme() == "file" {
        return Url::from_file_path(url.to_file_path().ok()?).ok();
    }
    Some(url)
}

fn location(row: &Value) -> Option<(Url, [u64; 4])> {
    let range = &row["range"];
    let coords = [
        range["start"]["line"].as_u64()?,
        range["start"]["character"].as_u64()?,
        range["end"]["line"].as_u64()?,
        range["end"]["character"].as_u64()?,
    ];
    if coords[..2] > coords[2..] {
        return None;
    }
    Some((document_uri(row["uri"].as_str()?)?, coords))
}

fn extends_references(first: &Value, warm: &Value) -> bool {
    use std::collections::HashSet;
    let sites = |result: &Value| {
        result
            .as_array()?
            .iter()
            .map(location)
            .collect::<Option<HashSet<_>>>()
    };
    matches!((sites(first), sites(warm)), (Some(old), Some(new)) if old.len() < new.len() && old.is_subset(&new))
}

fn reference_scope(result: &Value, uri: &str) -> &'static str {
    if result.is_null() || result.as_array().is_some_and(Vec::is_empty) {
        return "empty";
    }
    let (Some(rows), Some(requested)) = (result.as_array(), document_uri(uri)) else {
        return "unknown";
    };
    let mut scope = "document_only";
    for row in rows {
        let Some((document, _)) = location(row) else {
            return "unknown";
        };
        if document != requested {
            scope = "cross_file";
        }
    }
    scope
}

fn session(
    root: &Path,
    path: &Path,
    lang: &str,
    q: &Value,
    (p, cmd): (&Provider, PathBuf),
    module: Option<&languages::Language>,
    memory: memory::Budget,
) -> Result<Value> {
    let (mut c, init, package_version) = open_document(root, path, lang, p, cmd, memory)?;
    let caps = &init["capabilities"];
    let op = strv(q, "op");
    let method = match op {
        "rename" => "rename",
        "lsp" => strv(q, "method"),
        _ => bail!("bad operation"),
    };
    let key = match method {
        "definition" | "references" | "hover" | "implementation" | "typeDefinition" | "rename"
        | "documentSymbol" => format!("{method}Provider"),
        "diagnostics" => "diagnosticProvider".into(),
        _ => bail!("unsupported LSP method"),
    };
    let cap = &caps[&key];
    ensure!(
        method == "diagnostics" || (!cap.is_null() && cap != false),
        "unsupported {method}"
    );
    let mut params = json!({"textDocument":{"uri":c.uri},"position":{"line":q["line"].as_u64().unwrap_or(1).saturating_sub(1),"character":q["column"].as_u64().unwrap_or(1).saturating_sub(1)}});
    if method == "references" {
        params["context"] = json!({"includeDeclaration":true})
    }
    c.pause(initial_wait(module))?;
    let result = if method == "diagnostics" && cap.is_null() {
        c.pause(1800)?;
        c.diagnostics.clone().context("no diagnostics published")?
    } else {
        if method == "rename" {
            let new = strv(q, "new_name");
            ensure!(
                !new.is_empty()
                    && new.chars().enumerate().all(|(i, ch)| ch == '_'
                        || ch.is_ascii_alphabetic()
                        || i > 0 && ch.is_ascii_digit()),
                "invalid identifier"
            );
            if cap["prepareProvider"] == true {
                ensure!(
                    !c.request(2, "textDocument/prepareRename", params.clone())?
                        .is_null(),
                    "rename refused"
                )
            }
            params["newName"] = json!(new);
        }
        let method = if method == "diagnostics" {
            "diagnostic"
        } else {
            method
        };
        c.query_document(method, params)?
    };
    let reported = init["serverInfo"]["version"].as_str();
    let nested = reported
        .filter(|_| !p.version_pointer.is_empty())
        .and_then(|v| serde_json::from_str::<Value>(v).ok());
    let version = nested
        .as_ref()
        .and_then(|v| v.pointer(&p.version_pointer)?.as_str())
        .or(reported)
        .or(package_version.as_deref())
        .or_else(|| (!p.version.is_empty()).then_some(p.version.as_str()));
    let mut reply = json!({
        "server":p.command, "version":version, "language":lang,
        "capability":cap, "method":method, "result":result,
        "tree_peak_mib":c.peak, "memory":c.memory, "evidence":"inferred",
        "basis":"language server; zero-based UTF-16 ranges"
    });
    if method == "references" {
        reply["completeness"] = json!("unknown");
        reply["reference_scope"] = json!(reference_scope(&result, &c.uri));
        reply["reference_attempts"] = json!(c.reference_requests);
    }
    Ok(reply)
}

#[cfg(test)]
mod readiness;
