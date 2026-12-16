(import_statement) @import
(export_statement source: (_) @source) @import
(export_statement "*" source: (_) @star)
(import_statement (import_clause (identifier) @default) source: (_) @source)
(import_statement (import_clause (named_imports (import_specifier name: (_) @binding !alias))) source: (_) @source)
(import_statement (import_clause (named_imports (import_specifier name: (_) @original alias: (_) @binding))) source: (_) @source)
(export_statement (export_clause (export_specifier name: (identifier) @export !alias))) @statement
(export_statement (export_clause (export_specifier name: (identifier) @original alias: (identifier) @export))) @statement
(export_statement declaration: [(function_declaration name: (identifier) @published)
  (class_declaration name: (_) @published)
  (generator_function_declaration name: (identifier) @published)
  (lexical_declaration (variable_declarator name: (identifier) @published))
  (variable_declaration (variable_declarator name: (identifier) @published))])
