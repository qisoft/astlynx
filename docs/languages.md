# Language packages, API 1

Astlynx does not maintain a list of third-party packages or translate language names into package names. An author chooses the distribution channel and shares the exact install command. Only the installed files and bundled defaults participate in discovery. A repository cannot activate a plugin through a checkout or its dependencies.

For data-only rules tied to a library import, see [Library effect models](models.md) and the [Prisma example](../examples/prisma/model.toml).

## Use a package

```sh
astlynx language list
astlynx language check ./examples/go
astlynx install ./examples/go
astlynx languages "$PWD" --json
astlynx language remove go
astlynx language remove python
astlynx language restore python
```

The following names illustrate distribution options. Replace them with a publisher's actual package.

```sh
astlynx install npm:@publisher/language-example@1.2.3
astlynx install npm:example-language
astlynx install crate:example-language@1.2.3
astlynx install ./node_modules/@publisher/language-example
astlynx install ./example-language-1.2.3.tgz
astlynx install ./example-language-1.2.3.crate
```

Use a real directory for symlinked dependencies. npm runs `npm pack --ignore-scripts` in a temporary directory, using the user's configured npm service. An omitted version selects latest. The crate source requires an explicit version and uses curl over HTTPS to crates.io. Cargo build scripts and npm lifecycle scripts are never needed. Bare names have no implicit source. Local installs require neither network access nor a package manager.

**Trust the publisher before running check or install.** Grammar compilation and execution consume host resources. Provider commands and arguments run as your user when you request LSP operations. Review those settings, verify archives independently and pin versions. The reported digest identifies the accepted resources. It does not authenticate the publisher.

Install validates all grammar variants, queries, analyzer interfaces and extension conflicts before atomically replacing the snapshot in `$ASTLYNX_HOME/languages/<id>.pack`. The ID comes from the manifest. Installing the same ID replaces that module, including a bundled one. Removing a bundled ID disables it. Restore selects the embedded copy. The next daemon request sees the change, including through MCP. Requests in progress keep their snapshot. Reinstall after editing the original directory. Installation is local to the selected Astlynx home and affects all its projects. MCP can inspect active languages with `{"op":"languages","root":"/absolute/project"}`. Package management is CLI-only.

## Build a package

Start from [Go](../examples/go), or inspect [Python](../languages/python) and [TypeScript](../languages/typescript) for conditional models and dialects. A package lives in one directory. Place these files beside the npm package.json or Cargo.toml, with a single enclosing folder in a gzip tar archive. Include license notices. The loader reads up to 128 resources and limits the archive and expanded tar to 32 MiB each.

```toml
# language.toml
api = 1
id = "go"
version = "1.0.0"
extensions = ["go"]
grammar = "go"
config_files = ["go.mod", "go.sum"]
upstream = "tree-sitter-go@0.25.0"
```

Use case-sensitive extensions without dots. The grammar name matches the suffix of the exported Tree-sitter function. Copy the corresponding Tree-sitter WASM grammar to `grammar.wasm`. The bundled assets are unmodified npm package files named `tree-sitter-<grammar>.wasm` with the upstream LICENSE, pinned by each manifest's upstream field. For example, extract `package/tree-sitter-go.wasm` from the tarball produced by `npm pack --ignore-scripts tree-sitter-go@0.25.0`. Verify compatibility with `astlynx language check DIR`. A grammar alone supplies syntax diagnostics. Add rules for useful symbol queries.

- `config_files` matches basenames with one optional wildcard. Changes invalidate project summaries.
- `[[variants]]` accepts grammar, extensions, language_id and optional validator. Supply `<grammar>.wasm` for each variant. All variants share the other files. Use `language_ids` to map individual extensions to LSP document IDs.
- `family` groups related dialects for call traversal. The default is the package ID. The optional Node resolver and Oxc validators (`ts`, `tsx`) are host adapters. New dependency resolution algorithms still require host work. Other packages can bind relative imports using their own extensions.
- `syntax.toml` contains arrays of node kinds named definitions, calls and references. The visitor reads name, body and type fields on definitions, and function, constructor, macro or type on calls. Manifest value_nodes and function_values distinguish initializer expressions from function scopes.
- `queries/*.scm` files concatenate in lexical order. Use Tree-sitter queries for other node shapes. Avoid extracting the same fact in both syntax.toml and a query.

```scheme
(function_declaration name: (identifier) @definition) @scope
(call_expression function: (identifier) @call)
(import_declaration) @import
(inc_statement) @effect.mutation.increment
```

Pair @definition with an enclosing @scope and optional @type. @reference records an identifier. @call accepts an optional @receiver. Pair @member on a method name with @receiver on its declaring type when the type is defined outside its body, as in [Rust impl blocks](../languages/rust/queries/relationships.scm). @implementation records related names. Use @binding or @default with @source for imports, @original with @alias for renames and @star for re-exports. See [the import queries](../languages/typescript/queries/imports.scm). @effect.KIND records a proven syntax occurrence only. @model.KIND indicates inference. Use @ignore for predicate-only captures. Query matches use the first companion of each kind per match.

The Node adapter uses @published on exported declarations and @export on a public identifier with its enclosing @statement and optional @original. @callback marks a possible callback identifier. @injection pairs a local dependency name with an optional @receiver and @original.

```toml
# effects.toml
[models]
"time.Now" = "time"
"http.Get" = "network"
```

Models match call spellings. Conditional rules can also require a module-level import as in [Python](../languages/python/effects.toml). Dynamic dispatch and unresolved calls remain uncertain.

```toml
# providers.toml
[[providers]]
command = "gopls"
args = []
```

Providers are optional. Repeat the table for fallback servers. Commands must already be on PATH. The optional options table supplies initializationOptions. Set version_pointer to a JSON Pointer if a server encodes build metadata in its version string. The tsserver flag enables the Node-specific server setup. To create a server-only module, omit grammar and supply at least one provider. Parser operations skip its files. Users can also add a provider with language, extensions, command and args in the home providers.json array. See [provider configuration](architecture.md#providers).

## Optional analyzer.wasm

A grammar-backed package can append facts through an import-free WebAssembly module. Export memory and `analyze(i32) -> i64`. Each source gets a fresh instance. The host writes UTF-8 bytes at offset zero and passes their length. Reserve enough space for up to 2 MiB of input. Return a packed unsigned value with the JSON buffer address in the upper 32 bits and its byte length in the lower 32 bits.

```json
[{"kind":"model","name":"random","start":24,"end":30,"detail":"sample"}]
```

Offsets are UTF-8 byte ranges with an exclusive end. The nearest enclosing syntax scope owns each record. Supported kinds are calls, model, definitions, references, types, imports, implementations and diagnostics. Missing detail defaults to a source excerpt. The analyzer cannot emit proven effects. Limits per instance include 16 MiB of linear memory, 20 million fuel units, 4,096 records and 1 MiB of JSON. These limits apply to the analyzer, not the Tree-sitter grammar or LSP. Invalid output fails indexing. The [executable WAT example](../tests/e2e.rs) tests scope attribution and rejection of host imports.

## Distribute and test

Include the manifest, grammar assets, rules and license in the files selected by npm or Cargo. Cargo requires a target, which can be a documentation-only src/lib.rs. Inspect the result of `npm pack` or `cargo package`, then run `astlynx language check ARCHIVE` and install the archive in an isolated home. [scripts/plugins.py](../scripts/plugins.py) builds both formats and exercises a scoped package through a disposable loopback npm service. Run it from the checkout after a release build with Python 3, npm and Cargo. It publishes nothing.

To include a default in a custom build, place its directory under languages with the directory name equal to the manifest ID. Rebuild once. No list, Rust match arm or dependency on a language-specific Rust crate is required.
