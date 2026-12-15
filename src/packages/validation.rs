use crate::parser::Fact;

pub(crate) fn validate(mode: &str, s: &str, facts: &mut [Fact]) {
    let ty = match mode {
        "ts" => oxc_span::SourceType::ts(),
        "tsx" => oxc_span::SourceType::tsx(),
        _ => return,
    };
    let arena = oxc_allocator::Allocator::default();
    let check = oxc_parser::Parser::new(&arena, s, ty).parse();
    if !check.panicked && check.errors.is_empty() {
        for f in facts.iter_mut().filter(|f| f.kind == "diagnostics") {
            f.kind = "coverage";
            f.detail = "Tree-sitter recovery; Oxc accepted syntax".into();
        }
    }
}
