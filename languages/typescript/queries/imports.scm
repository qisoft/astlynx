(import_statement) @import
(export_statement source: (_) @source) @import
(export_statement "*" source: (_) @star)
(import_statement (import_clause (identifier) @default) source: (_) @source)
(import_statement (import_clause (named_imports (import_specifier name: (_) @binding !alias))) source: (_) @source)
(import_statement (import_clause (named_imports (import_specifier name: (_) @original alias: (_) @binding))) source: (_) @source)
