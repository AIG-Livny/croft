#!/usr/bin/env python3
"""Generate the physical-key table of `src/key_layout.rs` from the system's
XKB data, and check the committed table against it.

A terminal reports a modified key as the character the ACTIVE keyboard layout
puts on it, so the Latin letter a chord is named after is gone: `Ctrl+C` on a
Russian layout arrives as `Ctrl+с`. `key_layout.rs` maps such a letter back to
the letter the US layout prints on the same physical key, and this script
derives that mapping from authoritative data rather than from memory:

  * `/usr/share/X11/xkb/symbols/<layout>` (the symbols a key produces, with
    `include` followed) for what a layout puts on a key,
  * `.../symbols/us` for the physical letter, keyed by the same XKB key name
    (`<AD01>` is the same physical key of every layout),
  * `/usr/include/X11/keysymdef.h` for the keysym-name -> character step, which
    is NOT a formula: X11 allocated the Cyrillic keysyms out of Unicode order
    (`Cyrillic_io` is 0x06a3, not 0x0651), so the `U+xxxx` comment on each
    `#define` is the only trustworthy half of the line.

Only a letter whose layout symbol is non-ASCII and whose US symbol is a single
ASCII character is emitted. Those are the ones a chord can arrive as, and the
restriction is what makes the rewrite safe to apply without knowing which
layout the user is on: a Latin layout sends no non-ASCII letter with a
modifier, and an unmodified letter is never rewritten at all.

    ./scripts/gen_key_layout.py ru              # the table, to stdout
    ./scripts/gen_key_layout.py --check ru      # drift check against the source

A second layout goes in the same run when its letters do not sit elsewhere:
`... ru ua:legacy` is fine, and `... ru ua:legacy by:basic` refuses, because
Ukrainian puts `і` on `s` while Belarusian puts it on `b` and one letter can
only mean one physical key.
"""

import re
import sys

SYMBOLS = "/usr/share/X11/xkb/symbols"
KEYSYMDEF = "/usr/include/X11/keysymdef.h"
TABLE = "src/key_layout.rs"
START = "const PHYSICAL: &[(char, char)] = &["


def keysyms():
    """keysym name -> character, from the Unicode comment each define carries."""
    out = {}
    for line in open(KEYSYMDEF, encoding="latin-1"):
        m = re.search(r"#define\s+XK_(\w+)\s+0x[0-9a-fA-F]+\s*/\*\s*U\+([0-9A-Fa-f]{4,6})", line)
        if m:
            out[m.group(1)] = chr(int(m.group(2), 16))
    return out


def sections(text):
    """xkb_symbols section name -> body, plus which section the file defaults to.

    A section's keywords (`default`, `partial`, `modifier_keys`...) sit on the
    line above its header, so the default is whatever runs from the previous
    section's closing brace up to this header.
    """
    out, default = {}, None
    for m in re.finditer(r'xkb_symbols\s*"([^"]+)"\s*\{', text):
        i, depth = m.end(), 1
        while depth:
            if text[i] == "{":
                depth += 1
            elif text[i] == "}":
                depth -= 1
            i += 1
        name = m.group(1)
        out[name] = text[m.end():i - 1]
        if "default" in text[text.rfind("};", 0, m.start()) + 2:m.start()]:
            default = name
    return out, default


def merge(name, section, seen, table, ks):
    """key name -> its symbol levels, with the section's `include`s followed."""
    text = open(f"{SYMBOLS}/{name}", encoding="utf-8").read()
    secs, default = sections(text)
    section = section or default
    if (name, section) in seen:
        return table
    seen.add((name, section))
    for inc in re.finditer(r'include\s*"([^"]+)"', secs[section]):
        spec = inc.group(1).split("(")
        merge(spec[0], spec[1].rstrip(")") if len(spec) > 1 else None, seen, table, ks)
    for key in re.finditer(r"key\s*<(\w+)>\s*\{([^}]*)\}", secs[section], re.S):
        syms = re.search(r"\[([^\]]*)\]", key.group(2))
        if not syms:
            continue
        names = [s.strip() for s in syms.group(1).split(",") if s.strip()]
        table[key.group(1)] = [decode(n, ks) for n in names]
    return table


def decode(name, ks):
    if re.fullmatch(r"U[0-9A-Fa-f]{4,6}", name):
        return chr(int(name[1:], 16))
    return ks.get(name)


def physical(spec, ks):
    """(layout letter, US letter) for every key where the two layouts differ."""
    layout, _, section = spec.partition(":")
    table = merge(layout, section or None, set(), {}, ks)
    us = merge("us", None, set(), {}, ks)
    pairs = []
    for key, vals in sorted(table.items()):
        letter = vals[0] if vals else None
        if not letter or ord(letter) < 0x80:
            continue
        ours = (us.get(key) or [None])[0]
        if not ours or len(ours) != 1 or ord(ours) >= 0x80:
            print(f"# note {spec}: {key!r} puts {letter!r} on no single ASCII US "
                  f"key ({ours!r}); left out", file=sys.stderr)
            continue
        pairs.append((letter, ours))
    return pairs


def rust(c):
    return r"'\''" if c == "'" else f"'{c}'"


def in_rust(text):
    """The pairs the committed table holds, as Python characters."""
    at = text.index(START)
    body = text[at:text.index("\n];", at)]
    lits = [unescape(m.group(1)) for m in re.finditer(r"'((?:\\.|[^'])*)'", body)]
    return dict(zip(lits[0::2], lits[1::2]))


def unescape(s):
    return {"\\'": "'", "\\\\": "\\", "\\`": "`"}.get(s, s)


def main():
    args = sys.argv[1:]
    check = bool(args) and args[0] == "--check"
    specs = args[1:] if check else args
    ks, pairs = keysyms(), {}
    for spec in specs or ["ru"]:
        for letter, phys in physical(spec, ks):
            if pairs.setdefault(letter, phys) != phys:
                sys.exit(f"{letter!r} sits on {pairs[letter]!r} and on {phys!r}: "
                         f"one letter, two physical keys, one meaning")
            pairs[letter] = phys
    if not check:
        for letter, phys in sorted(pairs.items()):
            print(f"    ({rust(letter)}, {rust(phys)}),")
        return
    have = in_rust(open(TABLE, encoding="utf-8").read())
    if have != pairs:
        for letter in sorted(set(have) | set(pairs)):
            if have.get(letter) != pairs.get(letter):
                print(f"{TABLE}: {letter!r}: table {have.get(letter)!r}, XKB {pairs.get(letter)!r}")
        sys.exit(f"{TABLE} and the XKB data disagree")
    print(f"{TABLE}: {len(pairs)} letters match {', '.join(specs or ['ru'])}")


main()