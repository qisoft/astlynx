# Library effect models

Install a data-only package to recognize calls to an imported JavaScript or TypeScript library. Astlynx matches source syntax locally. The library itself can be absent, and no library code runs.

## Try Prisma

Run these commands from this repository. The example uses a temporary Astlynx home so your other projects keep their current settings.

```sh
(
  sandbox=$(mktemp -d)
  export ASTLYNX_HOME="$sandbox/state"
  root="$sandbox/project"
  mkdir "$root"
  cat > "$root/orders.ts" <<'TS'
import { PrismaClient as Client } from '@prisma/client'
const store = new Client()
function retry() {
  return store.$transaction([
    store.order.findMany(),
    store.order.update({ where: { id: 1 }, data: { attempts: { increment: 1 } } }),
    store.order.deleteMany({ where: { expired: true } })
  ])
}
TS
  astlynx model check ./examples/prisma
  astlynx install ./examples/prisma
  astlynx model list
  astlynx effects "$root" retry --json
  astlynx idempotence "$root" retry
  astlynx model remove prisma
  astlynx stop
)
```

The [example manifest](../examples/prisma/model.toml) reports `db.read` for the lookup, `db.write` for the update and both `db.write` and `db.delete` for deletion. The literal increment adds `mutation.increment`, so retrying may accumulate changes. The `transaction` event identifies the API call. It cannot establish which operations commit together.

Each match has `evidence: "inferred"`, a call chain and a `model` object containing the model ID, version, BLAKE3 digest, module and export. The version belongs to the model package. Astlynx does not verify the installed library version. Review the model against the version your application uses. Exact project `models` entries in `.astlynx.json` take priority, including an empty array. Existing language rules and spelling heuristics remain available for unmatched calls.

## Distribution and updates

Authors share the exact source. There is no Astlynx package catalog. The following remote names are illustrative.

```sh
astlynx model install ./examples/prisma
astlynx model install ./example-model.tgz
astlynx model install ./example-model.crate
astlynx model install npm:@publisher/example-model@1.2.3
astlynx model install crate:example-model@1.2.3
```

Use `model check SOURCE` for validation without installation. Both commands require `model.toml`. Generic `astlynx install SOURCE` also accepts [language packages](languages.md). The same archive layout, transport limits, npm script suppression and crates.io download rules apply. Place the manifest at the package root under one enclosing archive directory, beside any distribution metadata. Only the manifest is stored. Grammar assets, queries, providers and analyzers cannot accompany a model. A digest identifies content and does not authenticate its publisher.

Installation atomically replaces the same model ID in `$ASTLYNX_HOME/languages/<id>.model`. Models affect all projects in that home. They occupy a separate namespace from languages. A checkout cannot install its own models. Reinstall after editing the source package. Changes and removals update the active snapshot and invalidate affected indexes and cached answers on the next query, including MCP requests.

## Manifest API 1

Use a UTF-8 TOML file up to 64 KiB. Unknown fields and duplicate rules are rejected. The following model matches `cache.get()` after `import cache from "example-cache"`.

```toml
api = 1
id = "cache"
version = "1.0.0"
module = "example-cache"
export = "default"

[[rules]]
receiver = "static"
methods = ["get"]
effects = ["db.read"]
```

Use a bare or scoped npm package name and an exact named export or `default`. The ID uses ASCII letters, digits, underscores, plus signs and hyphens. Versions allow these characters in dot-separated components. Each rule supplies one or more method names and one to eight effect kinds. Two rules across any active packages cannot claim the same module, export, receiver and method.

| Receiver | Supported shape |
| --- | --- |
| `static` | `Imported.method()` |
| `instance` | `const c = new Imported(); c.method()` |
| `delegate` | `const c = new Imported(); c.table.method()` with one static member |

Optional `increment_in = "data"` checks the first argument for a literal `{ data: { field: { increment: value } } }`. Use `"update"` for the update branch of an upsert. Computed keys, duplicate properties and spreads along the matched path prevent this extra inference.

The matcher uses Oxc bindings in indexed project files with the ECMAScript family and Node resolver. It follows same-file value imports including renamed imports. It skips type-only imports, unresolved or shadowed bindings, mutable client variables, recognized project path aliases, computed receivers and files with incomplete extraction. An explicit path mapping or a workspace package with the same name suppresses the model. A baseUrl fallback suppresses it only when a matching project file is indexed. Cross-file client factories, re-exports, CommonJS, transaction callback parameters and calls inside dependency units are outside this model format. Runtime overrides can still change dispatch. Missing evidence leaves behavior unknown.
