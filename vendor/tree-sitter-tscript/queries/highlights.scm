; tscript: the language the Astra test suites are written in.
;
; Broad shapes first, specific ones last: tree-sitter-highlight paints the last
; capture that matches a range.

; A block's body is the request's expected answer or the received one: data the
; test compares against, not code.
(body) @text.literal

(comment) @comment
(directive) @keyword
(terminator) @punctuation.delimiter

; m4 runs before the parser; include(...) pulls in a macro library.
(m4_open) @function

; $(defmacro NAME ... declares a macro: the keyword, then its name.
(defmacro_open) @keyword
(defmacro_open (name) @function.macro)

; $(name ...) is a VM call; $(+ ...) and $(- ...) are the arithmetic forms.
(call_open (name) @function)
(call_open (operator) @operator)

; capture=on, lines=auto: the parameter's name is what the reader tracks.
(named_arg) @variable.parameter

(quoted) @string
(quote) @string.special
(brace) @punctuation.bracket
(paren_open) @punctuation.bracket
(paren_close) @punctuation.bracket