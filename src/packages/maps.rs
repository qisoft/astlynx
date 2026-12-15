use super::*;
use base64::Engine;
use sourcemap::SourceMap;

/// Maps are navigation hints only. Never fetch a URL or execute a loader.
fn load(file: &Path, dir: &Path, js: &str) -> Option<(SourceMap, PathBuf)> {
    let mut base = file.parent()?.to_owned();
    let url = js
        .lines()
        .rev()
        .take(5)
        .find_map(|s| s.trim().strip_prefix("//# sourceMappingURL="))?;
    let bytes = if url.starts_with("data:application/json") {
        base64::engine::general_purpose::STANDARD
            .decode(url.split_once(";base64,")?.1)
            .ok()?
    } else {
        if url.contains(':') || url.starts_with('/') {
            return None;
        }
        let map = file.parent()?.join(url).canonicalize().ok()?;
        if !map.starts_with(dir) || !map.is_file() || map.metadata().ok()?.len() > 4 * 1024 * 1024 {
            return None;
        }
        base = map.parent()?.to_owned();
        fs::read(map).ok()?
    };
    Some((SourceMap::from_slice(&bytes).ok()?, base))
}

pub(super) fn original(
    root: &Path,
    file: &Path,
    dir: &Path,
    code: &str,
    def: &unit::Definition,
) -> Option<Value> {
    let (map, base) = load(file, dir, code)?;
    let line = code.lines().nth(def.line - 1)?;
    let column = line.get(..def.column - 1)?.encode_utf16().count();
    let token = map.lookup_token((def.line - 1) as u32, column as u32)?;
    if token.get_dst_line() != (def.line - 1) as u32 {
        return None;
    }
    let src = token.get_source()?;
    let location = base
        .join(src)
        .canonicalize()
        .ok()
        .filter(|p| p.starts_with(dir) && p.is_file());
    let content = token
        .get_source_view()
        .and_then(|view| view.get_line(token.get_src_line()))
        .map(|line| line.chars().take(220).collect::<String>());
    Some(
        json!({"path":location.as_ref().and_then(|p|p.strip_prefix(root).ok()),"source":src,"line":token.get_src_line()+1,"utf16_column":token.get_src_col()+1,"snippet":content,"basis":"source map"}),
    )
}
