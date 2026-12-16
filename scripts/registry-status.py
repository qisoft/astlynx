"""Report existing release versions. Fail closed on network or API errors."""

import json
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from version import current

version = current()
for registry, url in {
    "cargo": f"https://crates.io/api/v1/crates/astlynx/{version}",
    "npm": f"https://registry.npmjs.org/astlynx/{version}",
}.items():
    request = Request(url, headers={"User-Agent": "astlynx (github.com/qisoft/astlynx)"})
    try:
        with urlopen(request, timeout=30) as response:
            data = json.load(response)["version"]
    except HTTPError as error:
        if error.code != 404:
            raise
        print(f"{registry}=missing")
        continue
    actual = data["num"] if registry == "cargo" else data
    if actual != version:
        raise SystemExit(f"Unexpected {registry} version {actual}")
    print(f"{registry}=published")
