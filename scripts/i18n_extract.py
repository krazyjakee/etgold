#!/usr/bin/env python3
"""Extract ETGold client UI translation keys, generate etgold-client.pot, and verify locale catalogs.

Usage:
    python3 scripts/i18n_extract.py --write-pot   # Regenerate etgold-client.pot from Rust sources
    python3 scripts/i18n_extract.py --check       # Verify .pot and all bundled .po catalogs
    python3 scripts/i18n_extract.py --report      # Print coverage summary per locale
"""

from __future__ import annotations

import argparse
import dataclasses
import pathlib
import re
import sys
from typing import Dict, List, Optional, Sequence, Set, Tuple

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
SRC_ROOT = REPO_ROOT / "crates" / "etgold-client" / "src"
LOCALE_DIR = REPO_ROOT / "crates" / "etgold-client" / "assets" / "locale" / "client"
POT_PATH = LOCALE_DIR / "etgold-client.pot"
BUNDLED_LOCALES = ("de", "es", "fr", "pl")

SINGULAR_FNS = frozenset({"tr", "tr_fmt", "tr_cow", "tr_shared", "with_tr", "tr_noop"})
PLURAL_FNS = frozenset(
    {"tr_plural", "tr_plural_fmt", "tr_n", "tr_plural_shared", "with_tr_plural"}
)
ALL_I18N_FNS = SINGULAR_FNS | PLURAL_FNS


@dataclasses.dataclass
class ExtractedEntry:
    msgid: str
    msgid_plural: Optional[str] = None
    refs: List[str] = dataclasses.field(default_factory=list)


@dataclasses.dataclass
class PoEntry:
    msgid: str
    msgid_plural: Optional[str]
    msgstr: Optional[str]
    msgstr_plural: Dict[int, str]
    fuzzy: bool
    line: int


@dataclasses.dataclass
class Token:
    kind: str  # "ident", "str", "punct"
    value: str
    line: int


def is_test_file(path: pathlib.Path) -> bool:
    rel = path.relative_to(SRC_ROOT).as_posix()
    if rel == "i18n.rs":
        return True
    parts = rel.split("/")
    if "tests" in parts:
        return True
    name = path.name
    return name == "tests.rs" or name.endswith("_tests.rs")


def strip_cfg_test_tail(source: str) -> str:
    """Truncate a file at a top-level `#[cfg(test)]` module so test-only keys are not extracted."""
    m = re.search(r"(?m)^#\[cfg\(test\)\]", source)
    return source[: m.start()] if m else source


def unescape_rust_string(raw: str) -> str:
    out: List[str] = []
    i = 0
    n = len(raw)
    while i < n:
        ch = raw[i]
        if ch != "\\":
            out.append(ch)
            i += 1
            continue
        i += 1
        if i >= n:
            break
        esc = raw[i]
        i += 1
        if esc == "n":
            out.append("\n")
        elif esc == "r":
            out.append("\r")
        elif esc == "t":
            out.append("\t")
        elif esc == "0":
            out.append("\0")
        elif esc == "\\":
            out.append("\\")
        elif esc == '"':
            out.append('"')
        elif esc == "'":
            out.append("'")
        elif esc == "\n" or (esc == "\r" and i < n and raw[i] == "\n"):
            if esc == "\r":
                i += 1
            while i < n and raw[i] in (" ", "\t", "\r", "\n"):
                i += 1
        elif esc == "x" and i + 2 <= n:
            out.append(chr(int(raw[i : i + 2], 16)))
            i += 2
        elif esc == "u" and i < n and raw[i] == "{":
            end = raw.find("}", i + 1)
            if end != -1:
                out.append(chr(int(raw[i + 1 : end], 16)))
                i = end + 1
        else:
            out.append(esc)
    return "".join(out)


def tokenize_rust(source: str) -> List[Token]:
    tokens: List[Token] = []
    i = 0
    n = len(source)
    line = 1
    while i < n:
        ch = source[i]
        if ch == "\n":
            line += 1
            i += 1
            continue
        if ch.isspace():
            i += 1
            continue
        # Line comment
        if ch == "/" and i + 1 < n and source[i + 1] == "/":
            nl = source.find("\n", i + 2)
            if nl == -1:
                break
            line += 1
            i = nl + 1
            continue
        # Nested block comment
        if ch == "/" and i + 1 < n and source[i + 1] == "*":
            depth = 1
            i += 2
            while i < n and depth > 0:
                if source[i] == "\n":
                    line += 1
                    i += 1
                elif source[i] == "/" and i + 1 < n and source[i + 1] == "*":
                    depth += 1
                    i += 2
                elif source[i] == "*" and i + 1 < n and source[i + 1] == "/":
                    depth -= 1
                    i += 2
                else:
                    i += 1
            continue
        # Raw string literal: r"...", r#"..."#, br#"..."#
        if (ch == "r" or (ch == "b" and i + 1 < n and source[i + 1] == "r")) and i + 1 < n:
            j = i + (2 if ch == "b" else 1)
            hashes = 0
            while j < n and source[j] == "#":
                hashes += 1
                j += 1
            if j < n and source[j] == '"':
                start_line = line
                j += 1
                closing = '"' + ("#" * hashes)
                end = source.find(closing, j)
                if end == -1:
                    break
                content = source[j:end]
                line += content.count("\n")
                if ch == "r":
                    tokens.append(Token("str", content, start_line))
                i = end + len(closing)
                continue
        # Byte string literal: b"..."
        if ch == "b" and i + 1 < n and source[i + 1] == '"':
            i += 2
            while i < n:
                c = source[i]
                if c == "\n":
                    line += 1
                if c == "\\":
                    i += 2
                    continue
                if c == '"':
                    i += 1
                    break
                i += 1
            continue
        # Normal string literal
        if ch == '"':
            start_line = line
            i += 1
            buf_start = i
            while i < n:
                c = source[i]
                if c == "\n":
                    line += 1
                    i += 1
                    continue
                if c == "\\":
                    if i + 1 < n and source[i + 1] == "\n":
                        line += 1
                    i += 2
                    continue
                if c == '"':
                    raw = source[buf_start:i]
                    tokens.append(Token("str", unescape_rust_string(raw), start_line))
                    i += 1
                    break
                i += 1
            continue
        # Character literal or lifetime
        if ch == "'":
            if i + 1 < n and source[i + 1] == "\\":
                end = source.find("'", i + 2)
                if end != -1:
                    i = end + 1
                    continue
            elif i + 2 < n and source[i + 2] == "'":
                i += 3
                continue
            i += 1
            continue
        # Identifier
        if ch.isalpha() or ch == "_":
            start = i
            i += 1
            while i < n and (source[i].isalnum() or source[i] == "_"):
                i += 1
            tokens.append(Token("ident", source[start:i], line))
            continue
        # Double-colon punctuation
        if ch == ":" and i + 1 < n and source[i + 1] == ":":
            tokens.append(Token("punct", "::", line))
            i += 2
            continue
        # Other punctuation
        tokens.append(Token("punct", ch, line))
        i += 1
    return tokens


def split_call_args(tokens: Sequence[Token], open_paren_idx: int) -> Optional[List[List[Token]]]:
    """Split tokens inside `(...)` starting at `open_paren_idx` into top-level comma-separated args."""
    args: List[List[Token]] = []
    current: List[Token] = []
    depth_paren = 1
    depth_bracket = 0
    depth_brace = 0
    i = open_paren_idx + 1
    while i < len(tokens):
        tok = tokens[i]
        if tok.kind == "punct":
            if tok.value == "(":
                depth_paren += 1
            elif tok.value == ")":
                depth_paren -= 1
                if depth_paren == 0:
                    if current or args:
                        args.append(current)
                    return args
            elif tok.value == "[":
                depth_bracket += 1
            elif tok.value == "]":
                depth_bracket -= 1
            elif tok.value == "{":
                depth_brace += 1
            elif tok.value == "}":
                depth_brace -= 1
            elif tok.value == "," and depth_paren == 1 and depth_bracket == 0 and depth_brace == 0:
                args.append(current)
                current = []
                i += 1
                continue
        current.append(tok)
        i += 1
    return None


def eval_str_arg(arg_tokens: Sequence[Token]) -> Optional[str]:
    """Evaluate a string-literal argument (including `concat!("a", "b")`)."""
    if len(arg_tokens) == 1 and arg_tokens[0].kind == "str":
        return arg_tokens[0].value
    if (
        len(arg_tokens) >= 4
        and arg_tokens[0].kind == "ident"
        and arg_tokens[0].value == "concat"
        and arg_tokens[1].kind == "punct"
        and arg_tokens[1].value == "!"
        and arg_tokens[2].kind == "punct"
        and arg_tokens[2].value == "("
    ):
        inner = split_call_args(arg_tokens, 2)
        if inner is None:
            return None
        parts: List[str] = []
        for sub in inner:
            if not sub:
                continue
            val = eval_str_arg(sub)
            if val is None:
                return None
            parts.append(val)
        return "".join(parts)
    return None


def extract_keys() -> Tuple[Dict[str, ExtractedEntry], List[str], List[str]]:
    """Extract all i18n keys from Rust production files under crates/etgold-client/src."""
    entries: Dict[str, ExtractedEntry] = {}
    dynamic_calls: List[str] = []
    errors: List[str] = []

    rs_files = sorted(p for p in SRC_ROOT.rglob("*.rs") if not is_test_file(p))
    for path in rs_files:
        rel = path.relative_to(REPO_ROOT).as_posix()
        source = strip_cfg_test_tail(path.read_text(encoding="utf-8"))
        tokens = tokenize_rust(source)
        for idx, tok in enumerate(tokens):
            if tok.kind != "ident" or tok.value not in ALL_I18N_FNS:
                continue
            # Must be a function call `fn(...)`, not a method call `.tr(...)` or `fn def`.
            if idx + 1 >= len(tokens) or tokens[idx + 1].kind != "punct" or tokens[idx + 1].value != "(":
                continue
            if idx > 0 and tokens[idx - 1].kind == "punct" and tokens[idx - 1].value == ".":
                continue
            if idx > 0 and tokens[idx - 1].kind == "ident" and tokens[idx - 1].value == "fn":
                continue

            args = split_call_args(tokens, idx + 1)
            if not args:
                continue
            ref = f"{rel}:{tok.line}"
            if tok.value in SINGULAR_FNS:
                msgid = eval_str_arg(args[0])
                if msgid is None:
                    expr = " ".join(t.value for t in args[0])
                    dynamic_calls.append(f"{ref}: {tok.value}({expr})")
                    continue
                if not msgid:
                    errors.append(f"{ref}: empty msgid in {tok.value}(\"\")")
                    continue
                entry = entries.get(msgid)
                if entry is None:
                    entries[msgid] = ExtractedEntry(msgid=msgid, refs=[ref])
                elif ref not in entry.refs:
                    entry.refs.append(ref)
            else:
                if len(args) < 2:
                    errors.append(f"{ref}: {tok.value} missing plural argument")
                    continue
                msgid = eval_str_arg(args[0])
                msgid_plural = eval_str_arg(args[1])
                if msgid is None or msgid_plural is None:
                    expr0 = " ".join(t.value for t in args[0])
                    expr1 = " ".join(t.value for t in args[1])
                    dynamic_calls.append(f"{ref}: {tok.value}({expr0}, {expr1})")
                    continue
                if not msgid or not msgid_plural:
                    errors.append(f"{ref}: empty msgid/msgid_plural in {tok.value}")
                    continue
                entry = entries.get(msgid)
                if entry is None:
                    entries[msgid] = ExtractedEntry(
                        msgid=msgid, msgid_plural=msgid_plural, refs=[ref]
                    )
                else:
                    if entry.msgid_plural is not None and entry.msgid_plural != msgid_plural:
                        errors.append(
                            f"{ref}: conflicting msgid_plural for {msgid!r}: "
                            f"{entry.msgid_plural!r} vs {msgid_plural!r}"
                        )
                    entry.msgid_plural = msgid_plural
                    if ref not in entry.refs:
                        entry.refs.append(ref)

    return entries, dynamic_calls, errors


def escape_po(text: str) -> str:
    return (
        text.replace("\\", "\\\\")
        .replace('"', '\\"')
        .replace("\t", "\\t")
        .replace("\r", "\\r")
        .replace("\n", "\\n")
    )


def format_po_field(keyword: str, value: str) -> List[str]:
    if "\n" not in value:
        return [f'{keyword} "{escape_po(value)}"']
    lines = [f'{keyword} ""']
    parts = value.split("\n")
    for idx, part in enumerate(parts):
        suffix = "\n" if idx < len(parts) - 1 else ""
        piece = part + suffix
        if piece:
            lines.append(f'"{escape_po(piece)}"')
    return lines


def render_pot(entries: Dict[str, ExtractedEntry]) -> str:
    out: List[str] = [
        "# ETGold client UI translation template.",
        "# Generated by scripts/i18n_extract.py — do not edit by hand.",
        "#",
        'msgid ""',
        'msgstr ""',
        '"Project-Id-Version: ETGold\\n"',
        '"MIME-Version: 1.0\\n"',
        '"Content-Type: text/plain; charset=UTF-8\\n"',
        '"Content-Transfer-Encoding: 8bit\\n"',
        '"Plural-Forms: nplurals=2; plural=(n != 1);\\n"',
        "",
    ]
    for msgid in sorted(entries.keys()):
        entry = entries[msgid]
        for ref in sorted(entry.refs):
            out.append(f"#: {ref}")
        out.extend(format_po_field("msgid", entry.msgid))
        if entry.msgid_plural is not None:
            out.extend(format_po_field("msgid_plural", entry.msgid_plural))
            out.append('msgstr[0] ""')
            out.append('msgstr[1] ""')
        else:
            out.append('msgstr ""')
        out.append("")
    return "\n".join(out)


def unescape_po(raw: str) -> str:
    out: List[str] = []
    i = 0
    n = len(raw)
    while i < n:
        ch = raw[i]
        if ch != "\\":
            out.append(ch)
            i += 1
            continue
        i += 1
        if i >= n:
            break
        esc = raw[i]
        i += 1
        if esc == "n":
            out.append("\n")
        elif esc == "r":
            out.append("\r")
        elif esc == "t":
            out.append("\t")
        elif esc == '"':
            out.append('"')
        elif esc == "\\":
            out.append("\\")
        else:
            out.append(esc)
    return "".join(out)


def parse_po_quoted(text: str, path: pathlib.Path, lineno: int) -> str:
    s = text.strip()
    if len(s) < 2 or s[0] != '"' or s[-1] != '"':
        raise ValueError(f"{path}:{lineno}: expected quoted string, got {s!r}")
    return unescape_po(s[1:-1])


def parse_po_file(path: pathlib.Path) -> Tuple[List[PoEntry], List[str]]:
    """Parse a .po/.pot file into entries (excluding the empty-msgid header)."""
    entries: List[PoEntry] = []
    errors: List[str] = []
    cur_msgid: Optional[str] = None
    cur_plural: Optional[str] = None
    cur_msgstr: Optional[str] = None
    cur_msgstr_plural: Dict[int, str] = {}
    cur_fuzzy = False
    cur_line = 0
    field: Optional[Tuple[str, Optional[int]]] = None
    seen: Set[str] = set()

    def flush() -> None:
        nonlocal cur_msgid, cur_plural, cur_msgstr, cur_msgstr_plural, cur_fuzzy, cur_line, field
        if cur_msgid is None:
            cur_fuzzy = False
            field = None
            return
        if cur_msgid != "":
            if cur_msgid in seen:
                errors.append(f"{path}:{cur_line}: duplicate msgid {cur_msgid!r}")
            seen.add(cur_msgid)
            entries.append(
                PoEntry(
                    msgid=cur_msgid,
                    msgid_plural=cur_plural,
                    msgstr=cur_msgstr,
                    msgstr_plural=dict(cur_msgstr_plural),
                    fuzzy=cur_fuzzy,
                    line=cur_line,
                )
            )
        cur_msgid = None
        cur_plural = None
        cur_msgstr = None
        cur_msgstr_plural = {}
        cur_fuzzy = False
        cur_line = 0
        field = None

    for lineno, raw in enumerate(path.read_text(encoding="utf-8").splitlines(), start=1):
        line = raw.strip()
        if not line:
            flush()
            continue
        if line.startswith("#,"):
            flags = {f.strip() for f in line[2:].split(",")}
            if "fuzzy" in flags:
                cur_fuzzy = True
            continue
        if line.startswith("#"):
            continue
        if line.startswith('"'):
            val = parse_po_quoted(line, path, lineno)
            if field is None:
                errors.append(f"{path}:{lineno}: orphan quoted string")
            elif field[0] == "msgid":
                cur_msgid = (cur_msgid or "") + val
            elif field[0] == "msgid_plural":
                cur_plural = (cur_plural or "") + val
            elif field[0] == "msgstr":
                cur_msgstr = (cur_msgstr or "") + val
            elif field[0] == "msgstr_n" and field[1] is not None:
                cur_msgstr_plural[field[1]] = cur_msgstr_plural.get(field[1], "") + val
            continue

        parts = line.split(None, 1)
        if len(parts) != 2:
            errors.append(f"{path}:{lineno}: malformed line: {line!r}")
            continue
        kw, rest = parts
        val = parse_po_quoted(rest, path, lineno)
        if kw == "msgid":
            if cur_msgid is not None:
                flush()
            cur_msgid = val
            cur_line = lineno
            field = ("msgid", None)
        elif kw == "msgid_plural":
            cur_plural = val
            field = ("msgid_plural", None)
        elif kw == "msgstr":
            cur_msgstr = val
            field = ("msgstr", None)
        elif kw.startswith("msgstr[") and kw.endswith("]"):
            idx = int(kw[7:-1])
            cur_msgstr_plural[idx] = val
            field = ("msgstr_n", idx)
        elif kw == "msgctxt":
            field = ("msgctxt", None)
        else:
            errors.append(f"{path}:{lineno}: unknown keyword {kw!r}")

    flush()
    return entries, errors


def check_catalog(
    lang: str, po_path: pathlib.Path, extracted: Dict[str, ExtractedEntry]
) -> List[str]:
    problems: List[str] = []
    if not po_path.is_file():
        return [f"{lang}: missing file {po_path}"]

    po_entries, parse_errors = parse_po_file(po_path)
    problems.extend(parse_errors)
    by_id: Dict[str, PoEntry] = {e.msgid: e for e in po_entries}
    min_forms = 3 if lang == "pl" else 2

    for msgid, exp in sorted(extracted.items()):
        entry = by_id.get(msgid)
        if entry is None:
            problems.append(f"{lang}: missing key {msgid!r}")
            continue
        if entry.fuzzy:
            problems.append(f"{lang}:{entry.line}: fuzzy entry {msgid!r}")
        if exp.msgid_plural is not None:
            if entry.msgid_plural != exp.msgid_plural:
                problems.append(
                    f"{lang}:{entry.line}: plural mismatch for {msgid!r}: "
                    f"expected {exp.msgid_plural!r}, got {entry.msgid_plural!r}"
                )
            for idx in range(min_forms):
                text = entry.msgstr_plural.get(idx, "")
                if not text:
                    problems.append(f"{lang}:{entry.line}: empty msgstr[{idx}] for {msgid!r}")
                elif text.count("%s") != exp.msgid_plural.count("%s"):
                    problems.append(
                        f"{lang}:{entry.line}: %s placeholder count mismatch in msgstr[{idx}] "
                        f"for {msgid!r}: expected {exp.msgid_plural.count('%s')}, got {text.count('%s')}"
                    )
        else:
            if entry.msgid_plural is not None:
                problems.append(f"{lang}:{entry.line}: unexpected msgid_plural for {msgid!r}")
            text = entry.msgstr or ""
            if not text:
                problems.append(f"{lang}:{entry.line}: untranslated key {msgid!r}")
            elif text.count("%s") != msgid.count("%s"):
                problems.append(
                    f"{lang}:{entry.line}: %s placeholder count mismatch for {msgid!r}: "
                    f"expected {msgid.count('%s')}, got {text.count('%s')}"
                )

    for msgid, entry in sorted(by_id.items()):
        if msgid not in extracted:
            problems.append(f"{lang}:{entry.line}: stale key {msgid!r}")

    return problems


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="ETGold client i18n extractor & verifier")
    parser.add_argument("--write-pot", action="store_true", help="Regenerate etgold-client.pot")
    parser.add_argument("--check", action="store_true", help="Check .pot and all bundled .po files")
    parser.add_argument("--report", action="store_true", help="Print detailed extraction report")
    parser.add_argument(
        "--show-dynamic", action="store_true", help="List dynamic tr*(expr) calls for auditing"
    )
    args = parser.parse_args(argv)

    extracted, dynamic_calls, extract_errors = extract_keys()
    if extract_errors:
        for err in extract_errors:
            print(f"ERROR: {err}", file=sys.stderr)
        return 1

    singular_count = sum(1 for e in extracted.values() if e.msgid_plural is None)
    plural_count = sum(1 for e in extracted.values() if e.msgid_plural is not None)
    pot_content = render_pot(extracted)

    if args.write_pot:
        POT_PATH.parent.mkdir(parents=True, exist_ok=True)
        POT_PATH.write_text(pot_content, encoding="utf-8")
        print(
            f"Wrote {POT_PATH.relative_to(REPO_ROOT)} "
            f"({len(extracted)} entries: {singular_count} singular, {plural_count} plural)."
        )

    if args.show_dynamic:
        print(f"Dynamic tr*() calls ({len(dynamic_calls)}):")
        for call in dynamic_calls:
            print(f"  {call}")

    if args.report:
        print(
            f"Extracted {len(extracted)} keys "
            f"({singular_count} singular, {plural_count} plural, {len(dynamic_calls)} dynamic calls)."
        )
        for lang in BUNDLED_LOCALES:
            po_path = LOCALE_DIR / f"{lang}.po"
            problems = check_catalog(lang, po_path, extracted)
            missing = sum(1 for p in problems if "missing key" in p or "untranslated" in p)
            stale = sum(1 for p in problems if "stale key" in p)
            other = len(problems) - missing - stale
            print(f"  {lang}.po: {missing} missing/untranslated, {stale} stale, {other} other issues")

    if args.check:
        all_problems: List[str] = []
        if not POT_PATH.is_file():
            all_problems.append(f"Missing template: {POT_PATH.relative_to(REPO_ROOT)}")
        elif POT_PATH.read_text(encoding="utf-8") != pot_content:
            all_problems.append(
                f"{POT_PATH.relative_to(REPO_ROOT)} is out of date; "
                "run `python3 scripts/i18n_extract.py --write-pot`"
            )
        for lang in BUNDLED_LOCALES:
            all_problems.extend(check_catalog(lang, LOCALE_DIR / f"{lang}.po", extracted))
        if all_problems:
            for prob in all_problems:
                print(f"FAIL: {prob}", file=sys.stderr)
            print(f"i18n check failed with {len(all_problems)} issue(s).", file=sys.stderr)
            return 1
        print(
            f"OK: {POT_PATH.relative_to(REPO_ROOT)} and {len(BUNDLED_LOCALES)} bundled catalogs "
            f"cover all {len(extracted)} keys ({singular_count} singular, {plural_count} plural)."
        )

    if not (args.write_pot or args.check or args.report or args.show_dynamic):
        parser.print_help()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
