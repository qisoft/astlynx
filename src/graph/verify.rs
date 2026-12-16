use super::*;

/// A provider starts a fresh process for every request. Bound the optional
/// check to one ambiguous site and run it outside the index transaction.
pub(crate) fn verify_call(
    home: &Path,
    root: &Path,
    modules: &[languages::Language],
    q: &Value,
    response: &mut Value,
) {
    let Some(site) = response["items"]
        .as_array_mut()
        .and_then(|items| items.iter_mut().find(|site| site["match"] == "name"))
    else {
        return;
    };
    let check = || -> Result<Value> {
        let path = root.join(strv(site, "path")).canonicalize()?;
        ensure!(path.starts_with(root) && path.is_file(), "invalid document");
        let text = fs::read_to_string(path)?;
        let (line, column) =
            position(&text, site).context("call expression changed or incomplete")?;
        let request = json!({"op":"lsp", "file":site["path"], "line":line, "column":column,
            "method":"definition", "provider":q["provider"]});
        lsp::run(home, root, &request, modules)
    };
    site["verification"] = check().unwrap_or_else(|e| json!({"unavailable":[e.to_string()]}));
}

// Call facts start at the expression in UTF-8 bytes. LSP needs the
// terminal identifier in UTF-16, possibly on a different line.
fn position(text: &str, site: &Value) -> Option<(usize, usize)> {
    let line = site["line"].as_u64()? as usize;
    let column = site["column"].as_u64()? as usize;
    let name = strv(site, "name");
    let expr = strv(site, "detail");
    let offset = text
        .split_inclusive('\n')
        .take(line.checked_sub(1)?)
        .map(str::len)
        .sum::<usize>()
        + column.checked_sub(1)?;
    let source = text.get(offset..)?;
    let prefix = if source.starts_with(expr) {
        expr.strip_suffix(name)?
    } else if source.starts_with(name) {
        "" // @call paired with a separate @receiver capture
    } else {
        return None;
    };
    let before = text.get(..offset + prefix.len())?;
    Some((
        before.matches('\n').count() + 1,
        before.rsplit('\n').next()?.encode_utf16().count() + 1,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_multiline_receiver() {
        let source = "let a = '🦀'; obj\n    .run()";
        let site = json!({"name":"run","detail":"obj\n    .run","line":1,"column":17});
        assert_eq!(position(source, &site), Some((2, 6)));
        let site = json!({"name":"run","detail":"obj.run","line":1,"column":17});
        assert_eq!(position("let a = '🦀'; obj.run()", &site), Some((1, 19)));
    }
}
