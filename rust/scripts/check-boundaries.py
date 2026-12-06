import json
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

ALLOWED = {"pp-api": {"pp-storage", "pp-services"}, "pp-source": {"pp-os"}, "pp-storage": {"pp-domain", "pp-contracts", "pp-os"}, "pp-core": {"pp-gateway", "pp-storage", "pp-source", "pp-net", "pp-api", "pp-services", "pp-perf", "pp-os"}, "pp-gateway": {"pp-drivers", "pp-net", "pp-os"}, "pp-server": {"pp-core"}, "pp-contracts": {"pp-api-types"}, "pp-desktop": {"pp-core", "pp-os"}, "pp-domain": set(), "pp-api-types": {"pp-domain"}, "pp-net": set(), "pp-drivers": {"pp-net", "pp-api-types"}, "pp-services": set(), "pp-perf": set(), "pp-testkit": set(), "pp-os": set()}
GATED = {"pp-core": {"pp-source", "pp-net", "pp-api", "pp-services"}, "pp-storage": {"pp-domain", "pp-contracts"}, "pp-api": {"pp-services"}}
assert all(GATED[package] <= ALLOWED[package] for package in GATED), GATED
# Test-support crates. Any package may use them, but only under [dev-dependencies],
# so they never reach a release binary. ALLOWED never lists them as a normal edge.
DEV_ONLY = {"pp-testkit"}
assert not any(DEV_ONLY & edges for edges in ALLOWED.values()), DEV_ONLY
# Test-only features. Only a [dev-dependencies] entry may enable one, so release
# builds never contain it. No feature table, default, or normal edge may.
TEST_ONLY_FEATURES = {"pp-storage": {"test-unmarked-writer"}, "pp-gateway": {"test-support"}}
# SQLite stays isolated to storage and testkit. No other crate may depend on
# SQLite outside [dev-dependencies] or name it in production source files.
SQLITE_CRATES = {"rusqlite", "libsqlite3-sys"}
SQLITE_OWNERS = {"pp-storage", "pp-testkit"}
SQLITE_IDENTIFIERS = {crate.replace("-", "_") for crate in SQLITE_CRATES}

RUST_TOKEN = re.compile(
    r"//[^\n]*|/\*|"
    r'(?P<lit>(?<![A-Za-z0-9_])(?:br|cr|r)(?P<hashes>\#*)".*?"(?P=hashes)|'
    r"(?<![A-Za-z0-9_])b?'(?:\\(?:u\{[0-9a-fA-F_]+\}|x[0-9a-fA-F]{2}|.)|[^'\\\n]|[\x80-\U0010FFFF])'|"
    r'(?<![A-Za-z0-9_])(?:b|c)?"(?:\\.|[^"\\])*")|'
    r"::|(?:r#)?[A-Za-z_][A-Za-z_0-9]*|[^\s]",
    re.DOTALL,
)
SEMICOLON_ITEMS = {"use", "type", "static", "let"}
BRACE_OR_SEMI_ITEMS = {
    "mod", "fn", "struct", "enum", "union", "trait", "impl", "macro_rules",
    "if", "match", "for", "while", "loop", "unsafe", "async",
}


def rebuild_edge_is_gated(package, dependency):
    if not dependency.get("optional", False):
        return False
    features = package.get("features", {})
    # GRE-1646: `default = ["desktop_rebuild"]` is the Rust-only image build.
    # Any other path from default to that feature, or a direct default
    # activation of the dependency, stays refused.
    reachable, pending = set(), [
        member for member in features.get("default", []) if member != "desktop_rebuild"
    ]
    while pending:
        member = pending.pop()
        if member not in reachable:
            reachable.add(member)
            pending.extend(features.get(member, []))
    name = dependency["name"]
    activation = {name, f"dep:{name}"}
    return "desktop_rebuild" not in reachable and f"dep:{name}" in features.get("desktop_rebuild", []) and all(
        feature == "desktop_rebuild" or not any(
            member in activation or member.startswith(f"{name}/")
            for member in members
        )
        for feature, members in features.items()
    )


def test_only_feature_violations(packages):
    found = []
    for package in packages:
        # Feature forwarding names a dependency by its key in Cargo.toml, which
        # is the `package = "..."` alias when one is set.
        packages_by_key = {dependency.get("rename") or dependency["name"]: dependency["name"]
                           for dependency in package["dependencies"]}
        for feature, members in package.get("features", {}).items():
            for member in members:
                owner, _, name = member.rpartition("/")
                owner = owner.removesuffix("?").removeprefix("dep:")
                owner = packages_by_key.get(owner, owner) if owner else package["name"]
                if name in TEST_ONLY_FEATURES.get(owner, set()) and not (
                        owner == package["name"] and feature == name and members == []):
                    found.append((package["name"], f"{feature} -> {member}"))
        for feature in TEST_ONLY_FEATURES.get(package["name"], set()):
            if package.get("features", {}).get(feature, []) != []:
                found.append((package["name"], f"{feature} must be an empty feature"))
        for dependency in package["dependencies"]:
            enabled = TEST_ONLY_FEATURES.get(dependency["name"], set()) & set(dependency.get("features", []))
            if enabled and dependency.get("kind") != "dev":
                found.append((package["name"], f"{dependency['name']}/{sorted(enabled)[0]}"))
    return found


def sqlite_dependency_violations(packages):
    return [
        (package["name"], dependency["name"])
        for package in packages
        if package["name"] not in SQLITE_OWNERS
        for dependency in package["dependencies"]
        if dependency["name"] in SQLITE_CRATES and dependency.get("kind") != "dev"
    ]


def violations(packages):
    return (
        [(package["name"], dependency["name"]) for package in packages
         for dependency in package["dependencies"]
         if dependency["name"].startswith("pp-") and not (
             # A package may dev-depend on itself to enable its test-only features.
             dependency["name"] == package["name"] and dependency.get("kind") == "dev"
         ) and (
             dependency.get("kind") != "dev" if dependency["name"] in DEV_ONLY else (
                 dependency["name"] not in ALLOWED[package["name"]]
                 or (dependency["name"] in GATED.get(package["name"], set())
                     and not rebuild_edge_is_gated(package, dependency))
             )
         )]
        + test_only_feature_violations(packages)
        + sqlite_dependency_violations(packages)
    )


def rust_tokens(text):
    tokens = []
    cursor = 0
    while match := RUST_TOKEN.search(text, cursor):
        value = match.group()
        cursor = match.end()
        if value == "/*":
            depth = 1
            while depth:
                comment = re.search(r"/\*|\*/", text[cursor:])
                if comment is None:
                    raise ValueError("unterminated Rust block comment")
                depth += 1 if comment.group() == "/*" else -1
                cursor += comment.end()
        elif match.group("lit") is not None:
            tokens.append('""')
        elif not value.startswith("//"):
            tokens.append(value)
    return tokens


def delimiter_pairs(tokens):
    pairs = {}
    stack = []
    closing = {"(": ")", "[": "]", "{": "}"}
    for index, token in enumerate(tokens):
        if token in closing:
            stack.append((index, closing[token]))
        elif token in (")", "]", "}"):
            if not stack or stack[-1][1] != token:
                raise ValueError(f"unmatched Rust delimiter {token!r} at token {index}")
            pairs[stack.pop()[0]] = index
    if stack:
        raise ValueError("unclosed Rust delimiter")
    return pairs


def has_wrapped_parens(tokens):
    if len(tokens) < 3 or tokens[1] != "(" or tokens[-1] != ")":
        return False
    depth = 0
    for index in range(1, len(tokens) - 1):
        if tokens[index] == "(":
            depth += 1
        elif tokens[index] == ")":
            depth -= 1
            if depth == 0:
                return False
    return depth == 1


def split_top_level_commas(tokens):
    groups = []
    depth = 0
    start = 0
    for index, token in enumerate(tokens):
        if token in ("(", "[", "{"):
            depth += 1
        elif token in (")", "]", "}"):
            depth -= 1
        elif token == "," and depth == 0:
            groups.append(tokens[start:index])
            start = index + 1
    groups.append(tokens[start:])
    return [group for group in groups if group]


def is_test_predicate(tokens):
    if len(tokens) == 1:
        return tokens[0].removeprefix("r#") == "test"
    if not has_wrapped_parens(tokens):
        return False
    op = tokens[0].removeprefix("r#")
    args = split_top_level_commas(tokens[2:-1])
    if op == "all":
        return any(is_test_predicate(arg) for arg in args)
    if op == "any":
        return bool(args) and all(is_test_predicate(arg) for arg in args)
    return False


def is_test_cfg_attribute(attr_tokens):
    return bool(attr_tokens) and attr_tokens[0].removeprefix("r#") == "cfg" and has_wrapped_parens(attr_tokens) and is_test_predicate(attr_tokens[2:-1])


def skip_visibility(tokens, cursor, end, pairs):
    if cursor < end and tokens[cursor] == "pub":
        cursor += 1
        if cursor < end and tokens[cursor] == "(":
            cursor = pairs[cursor] + 1
    return cursor


def skip_to_semicolon(tokens, cursor, end, pairs):
    while cursor < end:
        token = tokens[cursor]
        if token in ("(", "[", "{"):
            cursor = pairs[cursor] + 1
        elif token == ";":
            return cursor + 1
        else:
            cursor += 1
    return end


def skip_keyword_item(tokens, cursor, end, pairs, is_if):
    while cursor < end:
        token = tokens[cursor]
        if token in ("(", "["):
            cursor = pairs[cursor] + 1
        elif token == ";":
            return cursor + 1
        elif token == "{":
            cursor = pairs[cursor] + 1
            if is_if and cursor < end and tokens[cursor] == "else":
                cursor += 1
                continue
            if cursor < end and tokens[cursor] == ";":
                cursor += 1
            return cursor
        else:
            cursor += 1
    return end


def advance_member_group(tokens, cursor, end, pairs, saw_fat_arrow):
    token = tokens[cursor]
    next_cursor = pairs[cursor] + 1
    if token == "{" and saw_fat_arrow:
        return (next_cursor + 1 if next_cursor < end and tokens[next_cursor] == "," else next_cursor), True
    if token == "{" and cursor >= 1 and tokens[cursor - 1] == "!":
        return (next_cursor + 1 if next_cursor < end and tokens[next_cursor] == ";" else next_cursor), True
    return next_cursor, False


def skip_member_or_expr(tokens, cursor, end, pairs):
    if cursor < end and tokens[cursor] == "{":
        next_cursor = pairs[cursor] + 1
        return next_cursor + 1 if next_cursor < end and tokens[next_cursor] == ";" else next_cursor
    in_type = False
    angle_depth = 0
    saw_fat_arrow = False
    while cursor < end:
        token = tokens[cursor]
        if token in ("(", "[", "{"):
            cursor, done = advance_member_group(tokens, cursor, end, pairs, saw_fat_arrow)
            if done:
                return cursor
            continue
        if token == ":" and not in_type:
            in_type = True
        elif token == "=" and cursor + 1 < end and tokens[cursor + 1] == ">":
            saw_fat_arrow, in_type = True, False
            cursor += 2
            continue
        elif token == "=":
            in_type = False
        elif token == "<" and (in_type or (cursor >= 1 and tokens[cursor - 1] == "::")):
            angle_depth += 1
        elif token == ">" and angle_depth > 0:
            angle_depth -= 1
        elif angle_depth == 0 and token in (",", ";"):
            return cursor + 1
        cursor += 1
    return end


def skip_attached_item(tokens, cursor, end, pairs):
    while cursor + 1 < end and tokens[cursor] == "#" and tokens[cursor + 1] == "[":
        cursor = pairs[cursor + 1] + 1
    cursor = skip_visibility(tokens, cursor, end, pairs)
    if cursor >= end:
        return end
    head = tokens[cursor]
    nxt = tokens[cursor + 1] if cursor + 1 < end else None
    if head in SEMICOLON_ITEMS or (head == "const" and nxt not in ("{", "fn", "unsafe", "extern")) or (head == "extern" and nxt == "crate"):
        return skip_to_semicolon(tokens, cursor, end, pairs)
    if head in BRACE_OR_SEMI_ITEMS or head in ("const", "extern"):
        return skip_keyword_item(tokens, cursor, end, pairs, is_if=(head == "if"))
    return skip_member_or_expr(tokens, cursor, end, pairs)


def strip_scope(tokens, start, end, pairs):
    kept = []
    index = start
    while index < end:
        if (
            index + 2 < end
            and tokens[index] == "#"
            and tokens[index + 1] == "!"
            and tokens[index + 2] == "["
        ):
            close = pairs[index + 2]
            if is_test_cfg_attribute(tokens[index + 3:close]):
                return []
            kept.extend(tokens[index:close + 1])
            index = close + 1
        elif index + 1 < end and tokens[index] == "#" and tokens[index + 1] == "[":
            close = pairs[index + 1]
            if is_test_cfg_attribute(tokens[index + 2:close]):
                index = skip_attached_item(tokens, close + 1, end, pairs)
            else:
                kept.extend(tokens[index:close + 1])
                index = close + 1
        elif tokens[index] in ("(", "[", "{"):
            close = pairs[index]
            kept.append(tokens[index])
            kept.extend(strip_scope(tokens, index + 1, close, pairs))
            kept.append(tokens[close])
            index = close + 1
        else:
            kept.append(tokens[index])
            index += 1
    return kept


def rust_source_sqlite_uses(text):
    if not any(identifier in text for identifier in SQLITE_IDENTIFIERS):
        return []
    tokens = rust_tokens(text)
    pairs = delimiter_pairs(tokens)
    production = strip_scope(tokens, 0, len(tokens), pairs)
    uses = []
    in_use = False
    for index, token in enumerate(production):
        if token == "use":
            in_use = True
        elif in_use and token == ";":
            in_use = False
        else:
            ident = token.removeprefix("r#")
            if ident in SQLITE_IDENTIFIERS:
                prev_tok = production[index - 1] if index > 0 else None
                next_tok = production[index + 1] if index + 1 < len(production) else None
                prev_prev = production[index - 2] if index > 1 else None
                if in_use or prev_tok == "::" or next_tok == "::" or (prev_prev == "extern" and prev_tok == "crate"):
                    uses.append(ident)
    return uses


def is_production_source(src_dir, path):
    rel = path.relative_to(src_dir)
    return "tests" not in rel.parts[:-1] and path.name != "tests.rs" and not path.name.endswith("_tests.rs")


def source_sqlite_violations(packages):
    found = []
    for package in packages:
        if package["name"] in SQLITE_OWNERS:
            continue
        src_dir = Path(package["manifest_path"]).parent / "src"
        if not src_dir.is_dir():
            continue
        for path in sorted(src_dir.rglob("*.rs")):
            if is_production_source(src_dir, path):
                uses = rust_source_sqlite_uses(path.read_text())
                if uses:
                    found.append((package["name"], f"{path.relative_to(src_dir).as_posix()}: {uses[0]}"))
    return found


manifest = Path(__file__).resolve().parents[1] / "Cargo.toml"
cargo = shutil.which("cargo")
if cargo is None:
    raise SystemExit("cargo not found in PATH")
metadata = json.loads(subprocess.check_output([cargo, "metadata", "--manifest-path", str(manifest), "--locked", "--format-version", "1", "--no-deps"]))
package_names = {package["name"] for package in metadata["packages"]}
assert package_names == set(ALLOWED), {
    "unlisted_packages": sorted(package_names - set(ALLOWED)),
    "missing_packages": sorted(set(ALLOWED) - package_names),
}
assert not violations(metadata["packages"]), violations(metadata["packages"])
assert not source_sqlite_violations(metadata["packages"]), source_sqlite_violations(metadata["packages"])


def planted_sqlite_sources_rejected():
    rejected_snippets = (
        "use rusqlite::Connection;",
        "use ::rusqlite;",
        "pub use {anyhow::Result, rusqlite};",
        "extern crate rusqlite;",
        "extern crate libsqlite3_sys;",
        "pub fn open() { let _ = rusqlite::Connection::open_in_memory(); }",
        "pub fn ffi() -> i32 { libsqlite3_sys::SQLITE_OK }",
        "#[cfg(not(test))] use rusqlite::Connection;",
        "#[cfg(any(windows, test))] use rusqlite::Connection;",
        "#[cfg(test)] mod tests { use rusqlite::Connection; }\nuse rusqlite::Connection;",
    )
    allowed_snippets = (
        "#[cfg(test)] mod tests { use rusqlite::Connection; }",
        "#[cfg(all(test, feature = \"desktop_rebuild\"))] use rusqlite::Connection;",
        "#![cfg(test)]\nuse rusqlite::Connection;",
        "struct S { #[cfg(test)] map: std::collections::HashMap<String, rusqlite::Connection>, }",
        "// use rusqlite::Connection;\npub fn ok() -> &'static str { \"rusqlite::Connection\" }",
    )
    if not all(rust_source_sqlite_uses(snippet) for snippet in rejected_snippets):
        return False
    if any(rust_source_sqlite_uses(snippet) for snippet in allowed_snippets):
        return False
    with tempfile.TemporaryDirectory(prefix="pp-boundaries-") as directory:
        root = Path(directory)
        (root / "src" / "tests").mkdir(parents=True)
        (root / "src" / "tests.rs").write_text("use rusqlite::Connection;\n")
        (root / "src" / "extra_tests.rs").write_text("use rusqlite::Connection;\n")
        (root / "src" / "tests" / "helper.rs").write_text("use rusqlite::Connection;\n")
        fake_pkg = [{"name": "pp-api", "manifest_path": str(root / "Cargo.toml")}]
        if source_sqlite_violations(fake_pkg):
            return False
        (root / "src" / "fixtures.rs").write_text("use rusqlite::Connection;\n")
        if source_sqlite_violations(fake_pkg) != [("pp-api", "fixtures.rs: rusqlite")]:
            return False
        if source_sqlite_violations([{"name": "pp-storage", "manifest_path": str(root / "Cargo.toml")}]):
            return False
    return True


def planted_edges_rejected():
    """Fake graphs only. ALLOWED is not changed to make these pass."""
    cases = (
        ([{"name": "pp-os", "dependencies": [{"name": "pp-gateway"}]}], [("pp-os", "pp-gateway")]),
        ([{"name": "pp-contracts", "dependencies": [{"name": "pp-gateway"}]}], [("pp-contracts", "pp-gateway")]),
        ([{"name": "pp-domain", "dependencies": [{"name": "pp-net"}]}], [("pp-domain", "pp-net")]),
        ([{"name": "pp-storage", "dependencies": [{"name": "pp-testkit", "kind": "dev"}]}], []),
        ([{"name": "pp-storage", "dependencies": [{"name": "pp-testkit", "kind": None}]}], [("pp-storage", "pp-testkit")]),
        ([{"name": "pp-server", "dependencies": [{"name": "pp-testkit", "kind": "build"}]}], [("pp-server", "pp-testkit")]),
        ([{"name": "pp-testkit", "dependencies": [{"name": "pp-storage", "kind": None}]}], [("pp-testkit", "pp-storage")]),
        ([{"name": "pp-storage", "features": {"test-unmarked-writer": []}, "dependencies": [{"name": "pp-storage", "kind": "dev", "features": ["test-unmarked-writer"]}]}], []),
        ([{"name": "pp-storage", "dependencies": [{"name": "pp-storage", "kind": None}]}], [("pp-storage", "pp-storage")]),
        ([{"name": "pp-core", "dependencies": [{"name": "pp-storage", "kind": None, "features": ["test-unmarked-writer"]}]}], [("pp-core", "pp-storage/test-unmarked-writer")]),
        ([{"name": "pp-core", "features": {"desktop_rebuild": ["pp-storage/test-unmarked-writer"]}, "dependencies": []}], [("pp-core", "desktop_rebuild -> pp-storage/test-unmarked-writer")]),
        ([{"name": "pp-storage", "features": {"test-unmarked-writer": [], "default": ["test-unmarked-writer"]}, "dependencies": []}], [("pp-storage", "default -> test-unmarked-writer")]),
        ([{"name": "pp-core", "features": {"desktop_rebuild": ["store/test-unmarked-writer"]}, "dependencies": [{"name": "pp-storage", "rename": "store", "kind": None}]}], [("pp-core", "desktop_rebuild -> store/test-unmarked-writer")]),
        ([{"name": "pp-core", "features": {"desktop_rebuild": ["store?/test-unmarked-writer"]}, "dependencies": [{"name": "pp-storage", "rename": "store", "kind": None, "optional": True}]}], [("pp-core", "desktop_rebuild -> store?/test-unmarked-writer")]),
        ([{"name": "pp-core", "dependencies": [{"name": "pp-storage", "rename": "store", "kind": None, "features": ["test-unmarked-writer"]}]}], [("pp-core", "pp-storage/test-unmarked-writer")]),
        ([{"name": "pp-core", "dependencies": [{"name": "pp-storage", "rename": "store", "kind": "dev", "features": ["test-unmarked-writer"]}]}], []),
        ([{"name": "pp-api", "dependencies": [{"name": "rusqlite", "kind": None}]}], [("pp-api", "rusqlite")]),
        ([{"name": "pp-api", "dependencies": [{"name": "rusqlite", "kind": "build"}]}], [("pp-api", "rusqlite")]),
        ([{"name": "pp-api", "dependencies": [{"name": "libsqlite3-sys", "kind": None}]}], [("pp-api", "libsqlite3-sys")]),
        ([{"name": "pp-api", "dependencies": [{"name": "rusqlite", "kind": "dev"}]}], []),
        ([{"name": "pp-storage", "dependencies": [{"name": "rusqlite", "kind": None}]}], []),
        ([{"name": "pp-testkit", "dependencies": [{"name": "rusqlite", "kind": None}]}], []),
        ([{"name": "pp-core", "dependencies": [{"name": "pp-gateway", "kind": "dev", "features": ["test-support"]}]}], []),
        ([{"name": "pp-core", "dependencies": [{"name": "pp-gateway", "kind": None, "features": ["test-support"]}]}], [("pp-core", "pp-gateway/test-support")]),
        ([{"name": "pp-gateway", "features": {"test-support": [], "default": ["test-support"]}, "dependencies": []}], [("pp-gateway", "default -> test-support")]),
    )
    for package, dependencies in GATED.items():
        for dependency in sorted(dependencies):
            gated = {"name": package, "dependencies": [{"name": dependency, "optional": True}],
                     "features": {"default": [], "desktop_rebuild": [f"dep:{dependency}", f"{dependency}/desktop_rebuild"]}}
            refused = [(package, dependency)]
            cases += (([gated], []),
                      ([{**gated, "dependencies": [{"name": dependency, "optional": False}]}], refused),
                      ([{**gated, "features": {**gated["features"], "default": [f"dep:{dependency}"]}}], refused),
                      ([{**gated, "features": {**gated["features"], "default": ["desktop_rebuild"]}}], []),
                      ([{**gated, "features": {**gated["features"], "default": ["other"], "other": ["desktop_rebuild"]}}], refused),
                      ([{**gated, "features": {**gated["features"], "other": [f"{dependency}/other"]}}], refused))
    return all(violations(packages) == expected for packages, expected in cases) and planted_sqlite_sources_rejected()


# Always evaluate the planted edges. The field used to mirror `--self-test` in argv,
# so a real allow-list pass printed false when that flag was omitted.
rejected = planted_edges_rejected()
if not rejected:
    raise SystemExit("intentional boundary violation was not rejected")
print(json.dumps({"packages": len(metadata["packages"]), "allowed_edges": True, "intentional_violation_rejected": rejected}))
