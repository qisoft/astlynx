//! TypeScript normally stops at a public export and preserves its spelling.
//! Ask for a second semantic edit, never synthesize or trim replacements.
use super::*;
use oxc_ast::AstKind;
use oxc_span::{GetSpan, SourceType, Span};
use std::collections::HashSet;

pub(crate) fn needs_retry(edit: &Value, new: &str) -> Result<bool> {
    let prefix = format!("{new} as ");
    Ok(documents(edit)?.values().any(|edits| {
        edits
            .as_array()
            .is_some_and(|list| list.iter().any(|e| strv(e, "newText").starts_with(&prefix)))
    }))
}

pub(super) fn validate(
    graph: &graph::Graph<'_>,
    rename: &Rename,
    first: &Value,
    new: &str,
) -> Result<()> {
    ensure!(
        !oxc_syntax::keyword::is_reserved_keyword(new),
        "reserved TypeScript name"
    );
    let preserve = format!("{new} as {}", rename.original);
    let mut original = BTreeMap::new();
    let mut exports = BTreeMap::<_, HashSet<_>>::new();
    for (uri, edits) in documents(first)? {
        let path = Url::parse(uri)?
            .to_file_path()
            .map_err(|_| anyhow!("expected local URI"))?;
        let doc = rename
            .documents
            .get(&path)
            .context("TypeScript retry omitted a document")?;
        let seen = original.entry(path.clone()).or_insert_with(HashSet::new);
        for edit in edits.as_array().context("invalid edits")? {
            let range = (
                offset(&doc.before, &edit["range"]["start"])?,
                offset(&doc.before, &edit["range"]["end"])?,
            );
            ensure!(
                seen.insert(range) && doc.ranges.binary_search(&range).is_ok(),
                "inconsistent TypeScript rename ranges"
            );
            if edit["newText"] == preserve {
                exports.entry(path.clone()).or_default().insert(range);
            } else {
                ensure!(edit["newText"] == new, "non-identifier edit refused");
            }
        }
    }
    ensure!(
        !exports.is_empty(),
        "expected an unaliased TypeScript export"
    );
    let mut reachable: HashSet<_> = exports.keys().cloned().collect();
    let mut downstream = BTreeMap::<PathBuf, Vec<PathBuf>>::new();
    let mut required = HashSet::new();
    for (path, doc) in &rename.documents {
        let importer = path
            .strip_prefix(graph.root)?
            .to_str()
            .context("non UTF-8 path")?;
        let sources = check_document(
            path,
            doc,
            exports.remove(path).unwrap_or_default(),
            original.remove(path).unwrap_or_default(),
            new,
        )?;
        for spec in sources.imports.union(&sources.exports) {
            let file = graph
                .indexed_module(importer, spec)?
                .context("ambiguous TypeScript retry source")?;
            let source = Path::new(graph.root).join(file);
            required.insert(source.clone());
            if sources.exports.contains(spec) {
                downstream.entry(source).or_default().push(path.clone());
            }
        }
    }
    // A provider can jump across a file with no text edits. Require a chain
    // of named re-exports from an original preservation site, even for types.
    let mut pending: Vec<_> = reachable.iter().cloned().collect();
    while let Some(path) = pending.pop() {
        for next in downstream.remove(&path).unwrap_or_default() {
            if reachable.insert(next.clone()) {
                pending.push(next);
            }
        }
    }
    ensure!(
        required.is_subset(&reachable),
        "unproven TypeScript re-export chain"
    );
    Ok(())
}

fn range(span: Span) -> (usize, usize) {
    (span.start as usize, span.end as usize)
}

#[derive(Default)]
struct Sources {
    imports: HashSet<String>,
    exports: HashSet<String>,
}

impl Sources {
    // In a local export clause the identifier must already have been
    // resolved as a use of an import or validated by the first edit.
    fn record_export(&mut self, parent: AstKind<'_>, forwards_name: bool) -> bool {
        let AstKind::ExportNamedDeclaration(decl) = parent else {
            return false;
        };
        let Some(source) = &decl.source else {
            return false;
        };
        if forwards_name {
            self.exports.insert(source.value.to_string());
        } else {
            self.imports.insert(source.value.to_string());
        }
        true
    }
}

fn import_source<'a>(parent: AstKind<'a>) -> Result<&'a str> {
    let AstKind::ImportDeclaration(import) = parent else {
        bail!("missing TypeScript import declaration")
    };
    Ok(import.source.value.as_str())
}

fn namespace_sites(
    semantic: &oxc_semantic::Semantic<'_>,
    symbol: oxc_semantic::SymbolId,
    doc: &Document,
) -> Result<Vec<(usize, usize)>> {
    let nodes = semantic.nodes();
    let mut members = vec![];
    for reference in semantic.scoping().get_resolved_references(symbol) {
        let property = match nodes.parent_kind(reference.node_id()) {
            AstKind::StaticMemberExpression(m) => &m.property,
            AstKind::TSQualifiedName(q) => &q.right,
            _ => continue,
        };
        members.push((property.name, range(property.span)));
    }
    let edited = |site| doc.ranges.binary_search(&site).is_ok();
    let Some(&(name, _)) = members.iter().find(|(_, site)| edited(*site)) else {
        return Ok(vec![]);
    };
    let mut sites = vec![];
    for (member, site) in members {
        if member == name {
            ensure!(edited(site), "TypeScript retry omitted a namespace use");
            sites.push(site);
        }
    }
    Ok(sites)
}

// Without prefix/suffix text, shorthand could silently change a property key,
// and an explicit 'as' could be lost. Check the original syntax at every edit.
fn check_document(
    path: &Path,
    doc: &Document,
    mut exports: HashSet<(usize, usize)>,
    mut allowed: HashSet<(usize, usize)>,
    new: &str,
) -> Result<Sources> {
    let mut sources = Sources::default();
    let ty = SourceType::from_path(path).map_err(|_| anyhow!("unknown TypeScript document"))?;
    ensure!(ty.is_typescript(), "expected a TypeScript document");
    let arena = oxc_allocator::Allocator::default();
    let parsed = oxc_parser::Parser::new(&arena, &doc.before, ty).parse();
    ensure!(
        !parsed.panicked && parsed.errors.is_empty(),
        "invalid TypeScript syntax"
    );
    let built = oxc_semantic::SemanticBuilder::new()
        .with_check_syntax_error(true)
        .build(&parsed.program);
    ensure!(built.errors.is_empty(), "ambiguous TypeScript syntax");
    let edited = |span| doc.ranges.binary_search(&range(span)).is_ok();
    let mut identifiers = HashSet::new();
    for node in built.semantic.nodes().iter() {
        let name = match node.kind() {
            AstKind::IdentifierName(n) => n.name,
            AstKind::IdentifierReference(n) => n.name,
            AstKind::BindingIdentifier(n) => n.name,
            AstKind::ExportAllDeclaration(s) if s.exported.is_none() => {
                bail!("cannot exclude a TypeScript star export collision")
            }
            AstKind::ExportSpecifier(s) => {
                let local = range(s.local.span());
                if edited(s.local.span())
                    && !allowed.contains(&local)
                    && sources.record_export(
                        built.semantic.nodes().parent_kind(node.id()),
                        s.local.span() == s.exported.span(),
                    )
                {
                    allowed.insert(local);
                }
                ensure!(
                    s.exported.name() != new,
                    "possible TypeScript export collision"
                );
                if s.local.span() == s.exported.span() {
                    exports.remove(&range(s.local.span()));
                } else {
                    ensure!(
                        !edited(s.exported.span()),
                        "explicit export alias edit refused"
                    );
                }
                continue;
            }
            AstKind::ImportNamespaceSpecifier(s) => {
                ensure!(
                    !edited(s.local.span),
                    "explicit namespace alias edit refused"
                );
                // Only properties of the actual namespace binding qualify.
                // A parameter shadowing that binding has a different symbol.
                let symbol = s
                    .local
                    .symbol_id
                    .get()
                    .context("unresolved namespace import")?;
                let sites = namespace_sites(&built.semantic, symbol, doc)?;
                if sites.iter().any(|site| !allowed.contains(site)) {
                    sources.imports.insert(
                        import_source(built.semantic.nodes().parent_kind(node.id()))?.to_owned(),
                    );
                    allowed.extend(sites);
                }
                continue;
            }
            AstKind::ImportDefaultSpecifier(s) if edited(s.local.span) => {
                bail!("default import alias edit refused")
            }
            AstKind::ImportSpecifier(s) => {
                if edited(s.imported.span()) && allowed.insert(range(s.imported.span())) {
                    sources.imports.insert(
                        import_source(built.semantic.nodes().parent_kind(node.id()))?.to_owned(),
                    );
                }
                if !edited(s.local.span) {
                    continue;
                }
                ensure!(
                    s.imported.span() == s.local.span,
                    "explicit import alias edit refused"
                );
                let symbol = s
                    .local
                    .symbol_id
                    .get()
                    .context("unresolved TypeScript import")?;
                for r in built.semantic.scoping().get_resolved_references(symbol) {
                    let span = built.semantic.nodes().kind(r.node_id()).span();
                    ensure!(edited(span), "TypeScript retry omitted an import use");
                    allowed.insert(range(span));
                }
                continue;
            }
            AstKind::ObjectProperty(p) if p.shorthand && edited(p.key.span()) => {
                bail!("shorthand edit refused")
            }
            AstKind::BindingProperty(p) if p.shorthand && edited(p.key.span()) => {
                bail!("shorthand edit refused")
            }
            AstKind::AssignmentTargetPropertyIdentifier(p) if edited(p.binding.span) => {
                bail!("shorthand edit refused")
            }
            _ => continue,
        };
        ensure!(
            name != new,
            "possible TypeScript name collision in {}",
            path.display()
        );
        if edited(node.kind().span()) {
            identifiers.insert(range(node.kind().span()));
        }
    }
    ensure!(
        exports.is_empty(),
        "expected an unaliased TypeScript export"
    );
    ensure!(
        identifiers.len() == doc.ranges.len(),
        "expected complete TypeScript identifiers"
    );
    ensure!(
        identifiers.is_subset(&allowed),
        "unproven TypeScript retry edit outside an import or re-export"
    );
    Ok(sources)
}
