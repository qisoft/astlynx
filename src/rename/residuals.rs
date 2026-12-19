//! Advisory only. Preview uses validated snapshots. Verification reads the current checkout.
use super::{identifier, Rename};
use crate::{index::IGNORED, languages, *};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

const MAX_HITS: usize = 100;
const MAX_ENTRIES: usize = 50_000;
const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_FILE: usize = 2 * 1024 * 1024;

fn excluded(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    IGNORED.contains(&name)
        || name.starts_with('.')
        || lower.starts_with("id_rsa")
        || lower.starts_with("id_ed25519")
        || lower.split(['.', '-', '_']).any(|s| {
            matches!(
                s,
                "env"
                    | "secret"
                    | "secrets"
                    | "credentials"
                    | "password"
                    | "passwords"
                    | "privatekey"
                    | "pem"
                    | "key"
            )
        })
}

pub(super) fn read(path: &Path, max_file: usize, remaining: usize) -> Result<Vec<u8>> {
    ensure!(path.canonicalize()? == path, "unsafe path");
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.nlink() == 1 && meta.len() <= max_file as u64,
        "unsafe or large file"
    );
    let mut source = Vec::new();
    file.take(remaining.min(max_file) as u64 + 1)
        .read_to_end(&mut source)?;
    Ok(source)
}

// The context is a syntax hint. Even a bare identifier can be a homonym.
fn context(tree: Option<&tree_sitter::Tree>, start: usize, end: usize) -> &'static str {
    let Some(mut node) = tree.and_then(|t| t.root_node().descendant_for_byte_range(start, end))
    else {
        return "unknown";
    };
    let mut kind = "other";
    loop {
        match node.kind() {
            k if k.contains("comment") => return "comment",
            "template_substitution" | "interpolation" => break,
            k if k.contains("string") => kind = "string",
            "subscript_expression"
            | "subscript"
            | "index_expression"
            | "element_access_expression" => {
                if node
                    .named_child(0)
                    .is_some_and(|receiver| receiver.end_byte() <= start)
                {
                    return "dynamic_access";
                }
            }
            _ => {}
        }
        let Some(parent) = node.parent() else { break };
        node = parent;
    }
    kind
}

fn collect(
    hits: &mut Vec<Value>,
    path: &str,
    source: &str,
    language: Option<&languages::Language>,
    name: &str,
    ranges: &[(usize, usize)],
) -> bool {
    let mut tree = None;
    let mut offset = 0;
    for (row, line) in source.split_inclusive('\n').enumerate() {
        let (mut previous, mut column) = (0, 1);
        for (i, _) in line.match_indices(name) {
            let start = offset + i;
            let end = start + name.len();
            if line[..i].chars().next_back().is_some_and(identifier)
                || line[i + name.len()..]
                    .chars()
                    .next()
                    .is_some_and(identifier)
                || ranges.binary_search(&(start, end)).is_ok()
            {
                continue;
            }
            if hits.len() == MAX_HITS {
                return true;
            }
            column += line[previous..i].encode_utf16().count();
            previous = i;
            let syntax =
                tree.get_or_insert_with(|| language.and_then(|lang| lang.tree(source).ok()));
            hits.push(json!({"path":path, "line":row + 1, "column":column,
                "context":context(syntax.as_ref(), start, end)}));
        }
        offset += line.len();
    }
    false
}

pub(super) fn scan(
    root: &Path,
    home: &Path,
    modules: &[languages::Language],
    rename: &Rename,
    applied: bool,
) -> Value {
    let home = home.canonicalize().unwrap_or_else(|_| home.to_owned());
    let data_dir = home.clone();
    let walk = ignore::WalkBuilder::new(root)
        .require_git(false)
        .parents(false)
        .follow_links(false)
        .sort_by_file_name(Ord::cmp)
        .filter_entry(move |e| {
            e.depth() == 0
                || (e.path() != data_dir && e.file_name().to_str().is_some_and(|s| !excluded(s)))
        })
        .build();
    let mut hits = vec![];
    // A skip or an early stop may affect the edited paths themselves. Only
    // clear a path once we have searched the entire validated document.
    let mut incomplete: std::collections::BTreeSet<_> = rename
        .documents
        .keys()
        .map(|p| p.strip_prefix(root).unwrap())
        .collect();
    let (mut scanned, mut skipped, mut bytes) = (0, 0, 0);
    let mut limit = None;
    // Scan edited paths first. Git may track a document that a
    // later ignore rule hides from the advisory walk.
    enum Candidate<'a> {
        Edited(&'a Path),
        Discovered(ignore::DirEntry),
    }
    let edited = rename.documents.keys().map(|p| Ok(Candidate::Edited(p)));
    let discovered = walk.map(|entry| entry.map(Candidate::Discovered));
    for (n, entry) in edited.chain(discovered).enumerate() {
        if n == MAX_ENTRIES {
            limit = Some("entries");
            break;
        }
        let path = match &entry {
            Ok(Candidate::Edited(path)) => *path,
            Ok(Candidate::Discovered(e)) => {
                if e.error().is_some() {
                    skipped += 1;
                }
                if e.file_type().is_some_and(|t| t.is_dir())
                    || rename.documents.contains_key(e.path())
                {
                    continue;
                }
                if !e.file_type().is_some_and(|t| t.is_file()) {
                    skipped += 1;
                    continue;
                }
                e.path()
            }
            Err(_) => {
                skipped += 1;
                continue;
            }
        };
        let Some(rel) = path.strip_prefix(root).ok().and_then(Path::to_str) else {
            skipped += 1;
            continue;
        };
        if path.starts_with(&home) || rel.split('/').any(excluded) {
            skipped += 1;
            continue;
        }
        let language = languages::for_path(modules, rel).filter(|m| m.parses());
        if language.is_none()
            && !matches!(
                path.extension().and_then(|s| s.to_str()),
                Some("md" | "txt")
            )
        {
            continue;
        }
        if rel.len() > 512 {
            skipped += 1;
            continue;
        }
        let owned;
        let (source, ranges) = if let Some(doc) = rename.documents.get(path).filter(|_| !applied) {
            (doc.before.as_bytes(), doc.ranges.as_slice())
        } else {
            let Ok(s) = read(path, MAX_FILE, MAX_BYTES - bytes) else {
                skipped += 1;
                continue;
            };
            owned = s;
            (owned.as_slice(), &[][..])
        };
        bytes += source.len();
        if bytes > MAX_BYTES {
            limit = Some("bytes");
            break;
        }
        let Some(source) = std::str::from_utf8(source)
            .ok()
            .filter(|s| s.len() <= MAX_FILE && !s.contains('\0'))
        else {
            skipped += 1;
            continue;
        };
        scanned += 1;
        if source.contains(&rename.original)
            && collect(&mut hits, rel, source, language, &rename.original, ranges)
        {
            limit = Some("hits");
            break;
        }
        if matches!(entry, Ok(Candidate::Edited(_))) {
            incomplete.remove(Path::new(rel));
        }
    }
    json!({
        "identifier": rename.original.chars().take(128).collect::<String>(),
        "identifier_truncated": rename.original.chars().nth(128).is_some(),
        "ambiguous": true, "applied": false,
        "basis": "Lexical candidates in visible source, .md and .txt files. Review manually.",
        "coordinates": if applied { "after edits, 1-based line and UTF-16 column" } else { "before edits, 1-based line and UTF-16 column" },
        "hits": hits, "scanned": scanned, "skipped": skipped,
        "incomplete_edited_files": incomplete,
        "truncated": limit.is_some(), "limit": limit
    })
}
