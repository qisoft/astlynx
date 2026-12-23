//! What built-ins and well-known packages do. Data only, no resolution.

const ITERATORS: &[&str] = &[
    "map",
    "forEach",
    "filter",
    "some",
    "every",
    "find",
    "findIndex",
    "findLast",
    "findLastIndex",
    "flatMap",
    "reduce",
    "reduceRight",
];
/// Position of the callback of a method, and whether it must be a function.
pub(super) fn callback(method: &str) -> Option<(usize, bool)> {
    match method {
        "sort" | "toSorted" => Some((0, false)),
        "replace" | "replaceAll" => Some((1, false)),
        _ => ITERATORS.contains(&method).then_some((0, true)),
    }
}
pub(super) const ARRAY_WRITES: &[&str] = &[
    "push",
    "pop",
    "shift",
    "unshift",
    "splice",
    "sort",
    "reverse",
    "fill",
    "copyWithin",
];
/// What an object has without a declaration of its own.
pub(super) const INHERITED: &[&str] = &[
    "constructor",
    "hasOwnProperty",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toLocaleString",
    "toString",
    "valueOf",
    "__proto__",
    "__defineGetter__",
    "__defineSetter__",
    "__lookupGetter__",
    "__lookupSetter__",
];
const ITEMS: &[&str] = &["at", "find", "findLast", "pop", "shift", "get", "next"];
const ARRAYS: &[&str] = &[
    "map",
    "filter",
    "slice",
    "concat",
    "flat",
    "flatMap",
    "split",
    "toSorted",
    "toReversed",
    "toSpliced",
    "with",
    "splice",
    "matchAll",
    "entries",
    "keys",
    "values",
];
/// Names that only strings, arrays, numbers and dates commonly have. Assumed
/// harmless on a receiver of unknown type and counted.
const COMMON: &[&str] = &[
    "at",
    "charAt",
    "charCodeAt",
    "codePointAt",
    "concat",
    "endsWith",
    "entries",
    "every",
    "filter",
    "find",
    "findIndex",
    "findLast",
    "findLastIndex",
    "flat",
    "flatMap",
    "forEach",
    "getDate",
    "getDay",
    "getFullYear",
    "getHours",
    "getMilliseconds",
    "getMinutes",
    "getMonth",
    "getSeconds",
    "getTime",
    "getTimezoneOffset",
    "hasOwnProperty",
    "includes",
    "indexOf",
    "join",
    "keys",
    "lastIndexOf",
    "localeCompare",
    "map",
    "match",
    "matchAll",
    "normalize",
    "padEnd",
    "padStart",
    "reduce",
    "reduceRight",
    "repeat",
    "replace",
    "replaceAll",
    "search",
    "slice",
    "some",
    "split",
    "startsWith",
    "substring",
    "substr",
    "test",
    "toExponential",
    "toFixed",
    "toISOString",
    "toJSON",
    "toLocaleString",
    "toLowerCase",
    "toPrecision",
    "toReversed",
    "toSorted",
    "toString",
    "toUpperCase",
    "trim",
    "trimEnd",
    "trimStart",
    "valueOf",
    "values",
];

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Method {
    /// Reads the receiver.
    Read,
    Array,
    Collection,
    Unknown,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Shape {
    Array,
    Item,
    Plain,
}

pub(super) fn result(name: &str) -> Shape {
    if ITEMS.contains(&name) {
        Shape::Item
    } else if ARRAYS.contains(&name) {
        Shape::Array
    } else {
        Shape::Plain
    }
}

pub(super) fn array(name: &str) -> Method {
    if ARRAY_WRITES.contains(&name) {
        Method::Array
    } else {
        Method::Read
    }
}

pub(super) fn collection(name: &str) -> Method {
    match name {
        "set" | "add" | "delete" | "clear" => Method::Collection,
        _ => Method::Read,
    }
}

/// A method on a receiver whose type is not known.
pub(super) fn anywhere(name: &str) -> Method {
    if ARRAY_WRITES.contains(&name) {
        Method::Array
    } else if COMMON.contains(&name) {
        Method::Read
    } else {
        Method::Unknown
    }
}

/// Effect of a global function or method. An empty kind means none. Methods
/// that write their first argument return `assign`.
pub(super) fn global(path: &str, args: usize) -> Option<&'static str> {
    let (root, method) = path.split_once('.').unwrap_or((path, ""));
    Some(match (root, method) {
        ("Math", "random") => "random",
        ("Date", "now")
        | ("performance", "now")
        | ("process", "hrtime" | "hrtime.bigint" | "uptime") => "time",
        ("Date", "") if args == 0 => "time",
        ("Object", "assign" | "defineProperty" | "defineProperties" | "setPrototypeOf")
        | ("Reflect", "set" | "deleteProperty" | "defineProperty" | "setPrototypeOf") => "assign",
        ("crypto", "randomUUID" | "getRandomValues") => "random",
        ("fetch", "") | ("navigator", "sendBeacon") => "network",
        ("console", _) => "log",
        ("process", "exit" | "kill" | "abort") => "process",
        ("localStorage" | "sessionStorage", "getItem" | "key") => "storage.read",
        ("localStorage" | "sessionStorage", "setItem" | "removeItem" | "clear") => "storage.write",
        ("clearTimeout" | "clearInterval" | "clearImmediate" | "cancelAnimationFrame", "") => {
            "timer"
        }
        ("history", "pushState" | "replaceState" | "back" | "go") => "navigation",
        (
            "Math" | "JSON" | "Object" | "Number" | "String" | "Array" | "Reflect" | "Promise"
            | "Boolean" | "Symbol" | "BigInt" | "Date" | "Intl" | "Buffer" | "URL" | "Error"
            | "TypeError" | "RangeError" | "SyntaxError" | "ReferenceError" | "EvalError"
            | "AggregateError" | "URIError" | "DOMException" | "RegExp" | "Map" | "Set" | "WeakMap"
            | "WeakSet" | "WeakRef" | "Proxy" | "URLSearchParams" | "Headers" | "Request"
            | "Response" | "FormData" | "Blob" | "File" | "AbortController" | "AbortSignal"
            | "TextEncoder" | "TextDecoder" | "Event" | "CustomEvent" | "EventTarget"
            | "ReadableStream" | "WritableStream" | "TransformStream" | "ArrayBuffer"
            | "SharedArrayBuffer" | "DataView" | "Uint8Array" | "Uint8ClampedArray" | "Int8Array"
            | "Uint16Array" | "Int16Array" | "Uint32Array" | "Int32Array" | "Float32Array"
            | "Float64Array" | "BigInt64Array" | "BigUint64Array" | "Atomics" | "parseInt"
            | "parseFloat" | "isNaN" | "isFinite" | "encodeURIComponent" | "decodeURIComponent"
            | "encodeURI" | "decodeURI" | "escape" | "unescape" | "structuredClone" | "atob"
            | "btoa" | "crypto" | "performance",
            _,
        ) => "",
        (
            "process",
            "cwd" | "memoryUsage" | "memoryUsage.rss" | "cpuUsage" | "resourceUsage" | "getuid"
            | "getgid",
        ) => "environment",
        _ => return None,
    })
}

/// The result can lead back to an argument, or the call runs code of one.
pub(super) fn hands_back(path: &str) -> bool {
    matches!(
        path,
        "Object"
            | "Object.create"
            | "Object.fromEntries"
            | "Object.getPrototypeOf"
            | "Object.getOwnPropertyDescriptor"
            | "Object.getOwnPropertyDescriptors"
            | "Reflect.get"
            | "Reflect.getPrototypeOf"
            | "Reflect.getOwnPropertyDescriptor"
            | "Array.fromAsync"
            | "Promise.withResolvers"
            | "Proxy"
            | "WeakRef"
            | "ReadableStream"
            | "WritableStream"
            | "TransformStream"
    )
}

/// The call creates memory that other calls can write.
pub(super) fn buffer(path: &str) -> bool {
    let whole = |name: &str| typed(name) || matches!(name, "DataView" | "ArrayBuffer");
    let made = path.split_once('.');
    whole(path)
        || made.is_some_and(|(name, by)| typed(name) && matches!(by, "from" | "of"))
        || ["Buffer.alloc", "Buffer.from", "Buffer.concat"]
            .iter()
            .any(|p| path.starts_with(p))
}

/// A list of numbers in such memory.
pub(super) fn typed(path: &str) -> bool {
    path.ends_with("Array") && path != "Array" && !path.contains('.')
}

/// The first argument is an object that the function changes in place: its
/// numbers, or what other code can do with it.
pub(super) fn writes_argument(path: &str) -> bool {
    matches!(
        path,
        "Atomics.store"
            | "Atomics.add"
            | "Atomics.sub"
            | "Atomics.and"
            | "Atomics.or"
            | "Atomics.xor"
            | "Atomics.exchange"
            | "Atomics.compareExchange"
            | "Object.freeze"
            | "Object.seal"
            | "Object.preventExtensions"
            | "Reflect.preventExtensions"
    )
}

/// The method always fails on a list that is frozen or sealed.
pub(super) fn resizes(method: &str, args: usize, list: &super::shape::Shape) -> bool {
    match method {
        "push" | "unshift" if args > 0 => list.is_sealed(),
        "push" | "unshift" | "pop" | "shift" | "splice" => list.is_frozen(),
        _ => false,
    }
}

/// Functions that run a callback later.
pub(super) fn scheduler(path: &str) -> Option<bool> {
    Some(match path {
        "setTimeout"
        | "setImmediate"
        | "queueMicrotask"
        | "requestAnimationFrame"
        | "requestIdleCallback"
        | "process.nextTick" => false,
        "setInterval" => true,
        _ => return None,
    })
}

/// Effect of a function from a well-known package. Matched on the import, so
/// neither an alias nor an unrelated object with the same method confuses it.
/// `sql` is the statement text of a query, if known.
pub(super) fn package(module: &str, path: &str, sql: Option<&str>) -> Option<&'static str> {
    let module = module.strip_prefix("node:").unwrap_or(module);
    let module = module.strip_suffix("/promises").unwrap_or(module);
    let last = path.rsplit('.').next().unwrap_or(path);
    let first = path.split('.').next().unwrap_or(path);
    let has = |prefixes: &[&str]| {
        prefixes.iter().any(|p| {
            last.strip_prefix(p)
                .is_some_and(|rest| !rest.starts_with(|c: char| c.is_lowercase()))
        })
    };
    let statement = || match sql.map(|s| s.trim_start().to_ascii_lowercase()) {
        Some(s) if s.starts_with("select") || s.starts_with("show") => "db.read",
        Some(s) if s.starts_with("begin") || s.starts_with("start transaction") => "transaction",
        Some(s) if s.starts_with("commit") || s.starts_with("rollback") => "transaction",
        _ => "db.write",
    };
    Some(match module {
        "fs" | "fs-extra" | "graceful-fs" => {
            if has(&[
                "read",
                "readdir",
                "stat",
                "lstat",
                "fstat",
                "exists",
                "access",
                "opendir",
                "realpath",
                "createRead",
                "glob",
                "pathExists",
                "watch",
            ]) {
                "fs.read"
            } else if has(&[
                "write",
                "append",
                "mkdir",
                "mkdtemp",
                "rm",
                "rmdir",
                "unlink",
                "rename",
                "copy",
                "cp",
                "chmod",
                "chown",
                "truncate",
                "symlink",
                "link",
                "utimes",
                "createWrite",
                "output",
                "ensure",
                "remove",
                "move",
                "empty",
                "open",
            ]) {
                "fs.write"
            } else {
                return None;
            }
        }
        "axios" | "got" | "ky" | "undici" | "node-fetch" | "cross-fetch" | "superagent"
        | "ofetch" => match last {
            "create" | "extend" | "isAxiosError" | "isCancel" | "use" => "",
            // The client that a factory made, called itself.
            "create()" | "extend()" => "network",
            _ => match path.rsplit_once("().").map(|(maker, _)| maker) {
                Some(maker) if ["create", "extend"].contains(&maker.rsplit('.').next()?) => {
                    "network"
                }
                // A reply or a request that is still being built.
                Some(_) if REPLY.contains(&last) => "",
                Some(_) => return None,
                None => "network",
            },
        },
        "http" | "https" => match last {
            "get" | "request" => "network",
            _ => return None,
        },
        "crypto" => match last {
            "randomUUID" | "randomBytes" | "randomInt" | "getRandomValues" | "randomFill"
            | "randomFillSync" => "random",
            _ => "",
        },
        "uuid" => match last {
            "v1" | "v4" | "v6" | "v7" => "random",
            _ => "",
        },
        "nanoid" => match last {
            "nanoid" | "random" => "random",
            _ => return None,
        },
        "path" | "url" | "util" | "querystring" | "clsx" | "classnames" | "deepmerge" => "",
        "assert" => "invariant.check",
        "child_process" => "process",
        "events" | "eventemitter3" | "mitt" | "nanoevents" => match last {
            "emit" => "event",
            _ => return None,
        },
        "bullmq" | "amqplib" | "kafkajs" | "nats" => match last {
            "add" | "addBulk" | "send" | "sendBatch" | "publish" | "sendToQueue" => "event",
            _ => return None,
        },
        "nodemailer" => match last {
            "sendMail" => "network",
            _ => return None,
        },
        "pg" | "mysql" | "mysql2" | "postgres" | "sqlite3" | "better-sqlite3" => match last {
            "query" | "execute" | "run" | "exec" | "unsafe" => statement(),
            "all" => "db.read",
            "get" if first != "Pool" => "db.read",
            "Pool" | "Client" | "escape" | "escapeIdentifier" | "escapeLiteral" => "",
            _ => return None,
        },
        "redis" | "ioredis" => match last {
            "get" | "mget" | "hget" | "hgetall" | "exists" | "ttl" | "smembers" | "lrange"
            | "keys" | "scan" => "db.read",
            "publish" => "event",
            "createClient" | "duplicate" => "",
            "set" | "setex" | "setnx" | "del" | "incr" | "incrby" | "decr" | "decrby" | "hset"
            | "hdel" | "expire" | "lpush" | "rpush" | "lpop" | "rpop" | "sadd" | "srem"
            | "zadd" | "eval" => "db.write",
            _ => return None,
        },
        "@prisma/client" | "mongodb" | "mongoose" | "typeorm" | "sequelize" | "knex" => {
            match last {
                "$transaction" | "transaction" | "withTransaction" | "startTransaction" => {
                    "transaction"
                }
                "$queryRaw" => "db.read",
                "$executeRaw" => "db.write",
                "count" => "db.read",
                _ if has(&[
                    "insert",
                    "create",
                    "update",
                    "upsert",
                    "delete",
                    "destroy",
                    "remove",
                    "save",
                    "replace",
                    "bulkWrite",
                    "findOneAndUpdate",
                    "findOneAndDelete",
                    "findOneAndReplace",
                    "findByIdAndUpdate",
                    "findByIdAndDelete",
                    "increment",
                ]) =>
                {
                    "db.write"
                }
                _ if has(&[
                    "find",
                    "aggregate",
                    "countDocuments",
                    "groupBy",
                    "distinct",
                    "exists",
                ]) =>
                {
                    "db.read"
                }
                _ => return None,
            }
        }
        _ => return None,
    })
}

/// Methods that only read the reply of a request.
const REPLY: &[&str] = &[
    "json",
    "text",
    "blob",
    "arrayBuffer",
    "formData",
    "clone",
    "get",
    "has",
    "then",
    "catch",
    "finally",
];

/// Object keys that commonly carry a request identity.
pub(super) fn identity(key: &str) -> bool {
    let plain: String = key
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    plain.contains("idempoten") || plain == "requestid" || plain == "xrequestid"
}
