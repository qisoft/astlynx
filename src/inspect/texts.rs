//! Searches in sources that do not need a syntax tree.
use super::*;

/// Bytes of source that a search for assignments looks at.
const MAX_TEXTS: u64 = 32 << 20;

/// Sources of a search that does not need a syntax tree.
#[derive(Default)]
pub(super) struct Texts {
    /// The file of the last row. Rows come in order of their files.
    last: Option<(String, Option<String>)>,
    read: u64,
    /// Some file was not read.
    pub limited: bool,
}
impl Texts {
    /// Whether the name at this position can be the target of an assignment.
    pub fn written(&mut self, graph: &graph::Graph, row: &Value) -> Result<bool> {
        let path = strv(row, "path");
        if self.last.as_ref().is_none_or(|(p, _)| p != path) {
            let mut budget = MAX_TEXTS - self.read;
            let before = budget;
            let blob: String = graph.c.query_row(
                "SELECT blob FROM files WHERE root=? AND path=?",
                [graph.root, path],
                |r| r.get(0),
            )?;
            let text = context::read(Path::new(graph.root), path, &blob, &mut budget).ok();
            self.read += before - budget;
            self.limited |= text.is_none();
            self.last = Some((path.to_owned(), text));
        }
        let Some((_, Some(text))) = &self.last else {
            return Ok(false);
        };
        let at = |key: &str| row[key].as_u64().unwrap_or(1).max(1) as usize - 1;
        let start = match at("line") {
            0 => 0,
            line => match text.match_indices('\n').nth(line - 1) {
                Some((end, _)) => end + 1,
                None => return Ok(false),
            },
        };
        let after = text.get(start + at("column") + strv(row, "name").len()..);
        let after = after.unwrap_or_default().trim_start();
        // A comment can stand before the operator.
        let assigns = after.starts_with('=') && !after.starts_with("==");
        Ok(assigns && !after.starts_with("=>") || after.starts_with('/'))
    }
}
