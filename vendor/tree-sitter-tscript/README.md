# tree-sitter-tscript

Grammar for **tscript** — the language the Astra test suites are written in
(`src/ts/**/*.ts`). Three layers run under it: GNU m4 expands `include` and
`define`, `tscriptc` parses and expands `$(defmacro ...)` at compile time, and a
three-opcode string stack VM (`PUSH`/`CALL`/`CONC`) dispatches every `$(name)`
to a registered C++ function. It is unrelated to TypeScript and shares its `.ts`
extension with it.

The grammar is **line-anchored**, the way the real lexer reads the language:
every unit ends at its newline, and a block (`!!` request, `>>` expectation,
`??` send, `<<` receive, `%%` separator) owns the raw lines under it until a
blank line, `;;`, or the next line-start directive.

This crate is vendored here (not on crates.io) and wired into croft as a path
dependency: `build_ts_pack.rs` finds it under `vendor/`, packs its parse tables
into the binary, and compiles only its lexer natively.

## Regenerating

```bash
bun x tree-sitter-cli@0.26.8 generate   # keep the version at croft's tree-sitter version
```

`grammar.js` is the source of truth; `src/parser.c`, `src/grammar.json` and
`src/node-types.json` are generated from it.