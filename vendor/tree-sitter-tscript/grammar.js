// tscript: the language the Astra test suites are written in.
//
// Line-anchored, because that is how the real lexer reads the language: every
// unit ends at its newline, and a block (a `!!` request, a `>>` expectation)
// owns the raw lines under it until a blank line, `;;`, or the next directive.
module.exports = grammar({
  name: "tscript",

  extras: ($) => [/[ \t]+/],

  rules: {
    source_file: ($) => repeat($._unit),

    _unit: ($) => choice($.comment_line, $.block, $._plain_line),

    comment_line: ($) => prec.right(seq($.comment, optional("\n"))),
    _plain_line: ($) =>
      choice(prec.right(seq(repeat1($._token), optional("\n"))), "\n"),

    terminator: ($) => ";;",

    // A bare `include(` / `define(` is m4, which runs before the parser.
    m4_open: ($) =>
      seq(
        choice(
          "include",
          "define",
          "ifelse",
          "dnl",
          "patsubst",
          "translit",
          "regexp",
          "ifdef",
          "eval",
          "incr",
          "decr",
          "len",
          "substr",
          "changequote",
        ),
        "(",
      ),

    // `$(...)` is a VM call; `$(defmacro ...` declares a macro whose body the
    // braces on the following lines carry.
    // An empty `$()` is a legal no-op, a macro's name may start with a
    // digit (`0G9_definition`), and `$(+` / `$(-` are the arithmetic forms.
    defmacro_open: ($) => seq("$(", "defmacro", optional($.name)),

    call_open: ($) => seq("$(", optional(choice($.name, $.operator))),

    // !! >> ?? << %% at column 0, then the raw lines the request or expectation
    // carries, up to the first blank line.
    block: ($) =>
      prec.right(
        seq(
          $.directive,
          repeat($._token),
          "\n",
          repeat(seq($.body, "\n")),
        ),
      ),
    directive: ($) => token(prec(1, choice("!!", ">>", "??", "<<", "%%"))),
    body: ($) => repeat1($._body_token),

    // A body line is the text the run's output is compared against, so it has
    // no parameter syntax: `COUNT=0` inside an expectation is data, and a
    // named_arg there would colour half of it as a parameter.
    _body_token: ($) =>
      choice($.call_open, $.quoted, $.brace, $.paren_open, $.paren_close, $.quote, $.text),

    _token: ($) =>
      choice(
        $.defmacro_open,
        $.call_open,
        $.m4_open,
        $.terminator,
        $.quoted,
        $.brace,
        $.paren_open,
        $.paren_close,
        $.named_arg,
        $.quote,
        $.text,
      ),

    comment: ($) => token(seq("#", /[^\n]*/)),
    name: ($) => /[A-Za-z_0-9][A-Za-z0-9_]*/,
    operator: ($) => choice("+", "-", "*", "/", "%"),
    // One token, so a plain word never lexes as a half-named parameter: the
    // '=' is what makes it one.
    named_arg: ($) =>
      token(seq(/[A-Za-z_][A-Za-z0-9_]*/, "=", /[^()\s{}\n"#]*/)),
    quoted: ($) => token(seq('"', /[^"\\\n]*(\.[^"\\\n]*)*/, '"')),
    brace: ($) => choice("{", "}"),
    paren_open: ($) => "(",
    paren_close: ($) => ")",
    // A '"' may continue a word but never start one: the EDIFACT bodies the
    // tests carry end their lines with one, and a group's XML escapes them.
    text: ($) => /[^()\s{}\n"#][^()\s{}\n"]*/,
    quote: ($) => '"',
  },
});