# Frond language reference

This document describes the source syntax accepted by the Rust compiler in `core/src/ast/Parser.rs`. Type checking and runtime support are separate. A construct can parse successfully and still fail type checking, execution, or the `frondc native` backend.

The grammar below is a readable summary of the parser, not a generated parser input. When behavior is unclear, the parser and the positive and negative fixtures are authoritative.

## Source files

Source files use the `.frond` extension. Names are case-sensitive.

```text
letter       = "A".."Z" | "a".."z" ;
digit        = "0".."9" ;
identifier   = (letter | "_") { letter | digit | "_" } ;
line-comment = "//" { any-character-except-newline } ;
block-comment = "/*" { character | block-comment } "*/" ;
```

Identifiers are ASCII-only and case-sensitive. The lexer recognizes these case-sensitive keywords:

```text
fun type trait override pack pub import as
val var match if else async channel select atomic loop for in while
break continue return throw lazy defer this super
```

`true`, `false`, and `null` are literal tokens. The parser recognizes `void` as a literal in expression position. `This` is an identifier spelling that the type parser also accepts as the current type name.

Whitespace and comments separate tokens. Block comments can nest. Newlines are not statement terminators. A semicolon is also skipped as whitespace, so use braces and expression boundaries to make statements clear. Line breaks matter where the parser distinguishes a new expression from a call or index suffix, or from unary negation, reference, or dereference operators.

Integer literals include decimal, hexadecimal, octal, binary, underscore separators, and optional type suffixes. Examples include `42`, `1_000`, `0xFF`, `0o755`, `0b1010`, and `42u64`. Floating-point literals include decimal fractions, decimal exponents, hexadecimal floats, and optional type suffixes, as in `3.14`, `.5`, `1e-3`, `0x1.8p1`, and `3.14f32`.

The built-in numeric suffixes are `i8`, `i16`, `i32`, `i64`, `i128`, `isize`, `u8`, `u16`, `u32`, `u64`, `u128`, `usize`, `f16`, `f32`, `f64`, and `f128`. Unsuffixed integer and float literals use an expected type when one is available, then default to `i32` and `f64` respectively.

Character and string literals support UTF-8 text. Escapes include `\n`, `\r`, `\t`, `\0`, `\\`, escaped quotes, `\xHH`, `\uHHHH`, and `\u{H...}`. Strings interpolate expressions with `{expression}`. Write `{{` and `}}`, or escape braces, to include literal braces. Raw newlines are not allowed in string text outside an interpolation expression.

## Modules and declarations

```ebnf
module          = { module_item } ;
module_item     = declaration | top_level_statement | expression_item ;
top_level_statement = val_decl | var_decl | return_stmt | throw_stmt
                    | defer_stmt | while_stmt | for_stmt | loop_stmt ;
expression_item = expression [ "=" expression ] ;

declaration     = function_decl | type_decl | trait_decl
                | import_decl | pack_decl | public_global ;

function_decl   = { attribute } [ "pub" ] [ "async" ] "fun" identifier
                  [ type_params ] "(" [ parameters ] ")" ":" type
                  ( expression | raw_c_block ) ;

public_global   = "pub" ( val_decl | var_decl ) ;
import_decl     = [ "pub" ] "import" module_path
                  [ "as" identifier | "." "{" [ import_items ] "}" ] ;
import_items    = import_item { "," import_item } [ "," ] ;
import_item     = identifier [ "as" identifier ] ;
pack_decl       = [ "pub" ] "pack" identifier ;
module_path     = identifier { "." identifier } ;

attribute       = "@" identifier
                  [ "(" [ attribute_arg { "," attribute_arg } [ "," ] ")"
                  | string ] ;
attribute_arg   = string | identifier ;
raw_c_block     = "#{" { character } "}#" ;
```

### Imports and visibility

A module import binds one namespace in the importing file. The default name is the final path segment. For example, `import std.io` binds `io`, so its public children are available as `io.Fs` and `io.Path`. To call `println` directly, select it with `import std.io.Console.{println}`. The same rules apply to project modules.

```frond
import std.io as files
import std.io.Console.{println as say}

fun main(): void {
    val path: files.Path = files.Path.from("notes.txt")
    match files.Fs.exists(path).await() {
        Ok(found) => say("{found}")
        Error(e) => say(e.message)
    }
}
```

The annotation `files.Path` selects the public type. In `files.Path.from`, the same path names the module containing `from`. The compiler uses the type, value or module context to resolve a name. Use a more specific path or an alias when a reference remains ambiguous.

- `as` replaces the local name of a module or a selected member. A selective import binds only the listed names. To bind the namespace as well, use a separate import.
- A conflicting binding or repeated member binding is an error. Importing the same module twice under the same local name keeps the original binding and emits a warning. This includes selecting that child module from its parent.
- In a directory module, `pack.frond` exports each public child with `pub pack Name`. Every step along an exported path must be public, including the target declaration. A private parent hides its children even if a child is public. Deep paths, aliases and selective imports all obey this rule.
- Constructors, functions and global variables share the value namespace. A function or global cannot reuse a constructor name in its own module. A top-level sync/async function pair shares one import binding and must have matching visibility.

### Functions

Attributes are parsed on function declarations. `@extern`, `@c_include`, `@internal`, and raw C bodies have additional builtin-module restrictions enforced by semantic analysis.

Top-level functions must declare a return type. An `async fun` must declare its result as `Async<T>`, and an ordinary `fun` cannot return `Async<T>`. Calling an async function evaluates its arguments and creates a cold task. Its body starts on the first `.await()`.

```frond
import std.time.Timer.{Timer}

pub async fun fetch(): Async<i32> {
    Timer(1_000_000).await()
    42
}
```

## Types

```ebnf
type            = prefix_type | function_type ;
prefix_type     = "&" type | "&&" type | "*" type ;
function_type   = ( "(" [ type_list ] ")" | nullable_type ) "->" type
                | nullable_type ;
nullable_type   = primary_type { nullable_suffix } ;
nullable_suffix = "?" | "??" | "[]" | "[" integer "]" ;
primary_type    = module_path [ type_args ]
                | "This" | "this"
                | "(" type ")"
                | "(" record_type_fields ")" ;
type_args       = "<" type_list ">" ;
type_list       = type { "," type } [ "," ] ;
record_type_fields = identifier ":" type
                     { "," identifier ":" type } [ "," ] ;
```

Common built-in types are the numeric types above, `bool`, `char`, `str`, `void`, and `never`. Generic applications include `List<i32>`, `Map<str, i64>`, `Throw<T, E>`, and `Async<T>`. Function types include `() -> R`, `A -> R`, and `(A, B) -> R`.

Suffixes apply from left to right. For example, `i32?[]` is an array of nullable integers, while `i32[]?` is a nullable array. `T??` can be tokenized and parsed as two nullable suffixes, but semantic analysis rejects explicit nested nullable types.

`T[N]` is accepted as a sized-array type annotation. The current type checker does not enforce that size against an array value. `*T` is raw-pointer syntax intended for FFI. `&T` and `&&T` are reference types.

Type parameters can carry trait bounds or kinds.

```ebnf
type_params     = "<" type_param { "," type_param } [ "," ] ">" ;
type_param      = identifier [ ":" ( type_param_bounds | kind ) ] ;
type_param_bounds = trait_name | "(" trait_name { "," trait_name } [ "," ] ")" ;
trait_name      = module_path ;
trait_ref       = trait_name [ type_args ] ;
trait_refs      = trait_ref { "," trait_ref } [ "," ] ;
named_type_ref  = module_path [ type_args ] ;
named_type_refs = named_type_ref { "," named_type_ref } [ "," ] ;
kind            = "*" [ "->" kind ] | "(" kind ")" ;
```

Examples include `<T: Show>`, `<T: (Show, Counted)>`, and `<F: * -> *>`. Type-parameter bounds currently take trait names without type arguments. Implemented-trait and base-type entries may include them.

## Type, trait, and method declarations

```ebnf
type_decl       = [ "pub" ] "type" identifier [ type_params ] [ base_types ]
                  [ implemented_trait_clause ] "=" type_def [ method_block ] ;
base_types      = "(" [ named_type_refs ] ")" ;
implemented_trait_clause = ":" ( trait_refs | "(" [ trait_refs ] ")" ) ;
type_def        = sum_type | record_type_def | single_constructor | type ;
sum_type        = "|" constructor { "|" constructor } ;
record_type_def = "(" [ type_record_fields ] ")" ;
single_constructor = identifier "(" [ constructor_fields ] ")" ;
constructor     = identifier [ "(" [ constructor_fields ] ")" ] [ ":" type ] ;
constructor_fields = constructor_field { "," constructor_field } [ "," ] ;
constructor_field = [ "pub" ] identifier ":" type | type ;
type_record_fields = [ "pub" ] identifier ":" type
                     { "," [ "pub" ] identifier ":" type } [ "," ] ;
method_block    = "{" { method_decl } "}" ;

trait_decl      = [ "pub" ] "trait" identifier [ type_params ] [ trait_parents ]
                  "{" { associated_type | method_decl } "}" ;
trait_parents   = "(" [ trait_refs ] ")" ;
associated_type = "type" identifier [ ":" kind ] ;
method_decl     = [ "pub" ] [ "override" ] [ "async" ] "fun" [ "&" ]
                  identifier [ type_params ] "(" [ parameters ] ")" ":" type
                  [ "=" identifier "." identifier ] [ block ] ;
```

The leading `|` is required before the first variant in a sum type. A single constructor can also be written without it. A one-field positional constructor such as `type Meters = Meters(f64)` declares a newtype. Named fields use `name: Type`; positional fields use just a type.

Concrete base types appear before the `:` that lists implemented traits. For example, `type Dog(Animal): Pet = Dog(name: str) { ... }`.

Method receivers are implicit. `fun &name(...)` marks the receiver as `&this`; without `&`, the receiver is by value. A method can delegate with `= Trait.method`, optionally followed by its own block body.

Associated types and kind annotations have parser representations, but their semantic support is limited. Parsing them successfully does not guarantee that declarations using them can be checked or compiled.

## Functions, statements, and blocks

```ebnf
parameters      = parameter { "," parameter } [ "," ] ;
parameter       = identifier [ ":" type ] ;
block           = "{" { statement } [ expression ] "}" ;

statement       = val_decl | var_decl | local_function | local_type | local_trait
                | return_stmt | throw_stmt | defer_stmt
                | "break" | "continue" | while_stmt | for_stmt | loop_stmt
                | expression_stmt ;
val_decl        = "val" identifier [ ":" type ] "=" expression ;
var_decl        = "var" identifier [ ":" type ] "=" expression ;
local_function  = "fun" identifier [ type_params ] "(" [ parameters ] ")"
                  [ ":" type ] expression ;
local_type      = "type" identifier [ type_params ] [ base_types ]
                  [ implemented_trait_clause ] "=" type_def [ method_block ] ;
local_trait     = "trait" identifier [ type_params ] [ trait_parents ]
                  "{" { associated_type | method_decl } "}" ;
return_stmt     = "return" [ expression ] ;
throw_stmt      = "throw" expression ;
defer_stmt      = "defer" expression [ "=" expression ] ;
while_stmt      = "while" expression unary_expr ;
for_stmt        = "for" identifier "in" expression unary_expr ;
loop_stmt       = "loop" unary_expr ;
expression_stmt = expression [ assignment ] ;
assignment      = "=" expression | compound_assignment expression ;
compound_assignment = "+=" | "-=" | "*=" | "/=" | "%=" | "&=" | "|=" | "^=" | "<<=" | ">>=" ;
```

The last expression in a block supplies its value. Declarations and statements do not need trailing semicolons. Local functions may omit their return annotation when it can be inferred. Parameters may omit annotations when inference can determine their types. Top-level assignment items accept `=`, while compound assignment is parsed as a block statement.

`if`, `while`, `for`, `match`, and match guards normally take conditions without C-style wrapping parentheses. Parentheses that group only part of a larger expression remain valid, as in `if (n & 1) == 0 { ... }`.

## Lambdas and expressions

The lambda syntax accepted by the parser is `fun(params): ReturnType body` and `async fun(params): ReturnType body`. The return annotation is required. `(params) => expression` is not a Frond lambda form.

```frond
val double = fun(x: i32): i32 { x * 2 }
val add = fun(a: i32, b: i32): i32 a + b
val async_value = async fun(): Async<i32> { 42 }
```

Expressions include literals, names, calls, member access, method calls, arrays, record values, blocks, conditionals, matches, lambdas, casts, propagation, and operators.

```ebnf
expression      = cast_expr { binary_operator cast_expr } ;
cast_expr       = unary_expr { "as" cast_type } ;
unary_expr      = { unary_operator } postfix_expr ;
unary_operator  = "!" | "~" | "&" | "&&" | "*" | "-" ;
postfix_expr    = primary { call_suffix | member_suffix | index_or_slice | "?" | "!" } ;
primary         = literal | identifier | "channel" | "this" | "super"
                | parenthesized_expr | array | record | block | if_expr
                | match_expr | lambda | select_expr | "lazy" expression
                | "atomic" primary | inline_trait ;
parenthesized_expr = "()" | "(" expression ")" ;
call_suffix     = [ type_args ] "(" [ arguments ] ")" ;
member_suffix   = "." identifier [ call_args ]
                | "?." identifier [ call_args ] ;
index_or_slice  = "[" expression "]"
                | "[" expression ( ".." | "..=" ) expression "]" ;
call_args       = [ type_args ] "(" [ arguments ] ")" ;
cast_type       = "&" cast_type | "&&" cast_type | "*" cast_type
                | cast_name { nullable_suffix } ;
cast_name       = module_path | "This" | "this" ;
arguments       = expression { "," expression } [ "," ] ;
if_expr         = "if" expression unary_expr [ "else" unary_expr ] ;
match_expr      = "match" expression "{" { match_arm [ "," ] } "}" ;
match_arm       = pattern [ "if" expression ] "=>" ( expression | control_stmt ) ;
control_stmt    = return_stmt | throw_stmt | "break" | "continue" ;
lambda          = [ "async" ] "fun" "(" [ parameters ] ")" ":" type expression ;
inline_trait    = "trait" "{" { method_decl } "}" ;
literal         = integer | float | character | string
                | "true" | "false" | "null" | "void" ;
array           = "[" [ array_elements | expression "," ".." expression ] "]" ;
array_elements  = expression { "," expression } [ "," ] ;
record          = "(" record_expr_fields ")"
                | "(" "..." expression [ "," record_expr_fields ] ")"
                | "(" record_expr_fields "," "..." expression [ "," record_expr_fields ] ")" ;
record_expr_fields = record_expr_field { "," record_expr_field } [ "," ] ;
record_expr_field = identifier ":" expression ;
binary_operator = "??" | "||" | "&&" | "|" | "^" | "&"
                | "<<" | ">>" | "==" | "!=" | "===" | "!=="
                | "<" | ">" | "<=" | ">=" | ".." | "..="
                | "+" | "-" | "++" | "*" | "/" | "%" ;
```

Repeated direct function calls such as `f(a)(b)` are rejected. Bind a partial result or use a normal function value instead.

Operator precedence, from strongest to weakest, is postfix operations, unary operations, `as`, `* / %`, `+ - ++`, `<< >>`, ranges, comparisons, equality, bitwise `&`, `^`, `|`, logical `&&`, `||`, then right-associative `??`. Equality also includes reference identity `===` and `!==`. Cast targets exclude generic and function types.

Match and select arms can be separated by commas. The parser also accepts omitted commas when it can identify the end of an arm expression.

## Patterns

```ebnf
pattern         = primary_pattern { "|" primary_pattern } ;
primary_pattern = "_" | binding_pattern | pattern_literal
                | constructor_pattern | record_pattern ;
binding_pattern = identifier | ( "val" | "var" ) identifier ;
pattern_literal = integer | float | character | string
                | "true" | "false" | "null" ;
constructor_pattern = module_path [ "(" [ pattern_list ] ")" ] ;
record_pattern  = "()" | "(" record_pattern_fields ")"
                | "(" pattern [ "," pattern_list ] [ "," ] ")" ;
record_pattern_fields = identifier ":" pattern
                         { "," identifier ":" pattern } [ "," ] ;
pattern_list    = pattern { "," pattern } [ "," ] ;
```

Patterns support wildcard and variable bindings, literal values, constructors, nested patterns, record fields, or-patterns, and `if` guards on match arms. A negative numeric literal is not a direct pattern. Use a guard such as `n if n < 0`. Positional patterns such as `(a, b)` destructure every record field in declaration order, while named patterns such as `(x: a)` select fields by name. Both forms require an anonymous record or a declared `record` type. The empty pattern `()` matches `void`. ADT constructors use constructor patterns such as `Pair(a, b)`. Matching a record pattern against another type, using the wrong number of positional fields, or referring to an unknown field is a semantic error.

## Coroutine handles

Calling an `async fun` evaluates its arguments and returns a cold `Async<T>` handle. The Rust host and LLVM backend start the task on the current thread when `task.await()` is first called. Await returns `T` on completion and propagates cancellation if the task was cancelled. The task runs at most once, and repeated awaits share its result. Inside an async function, another async call stays cold unless explicitly awaited. Returning that handle requires a nested result type such as `Async<Async<T>>`. `task.cancel()` returns `void` and requests cooperative cancellation. See [coroutines](README.md#coroutines) for scheduling, cleanup and thread boundaries.

## Throw and propagation rules

The `?` operator accepts a nullable value or a `Throw<T, E>` value. Nullable propagation requires the current function body to return a nullable value or `void`. Throw propagation requires a `Throw<T, E>` or `void` result. In a `Throw`-returning function, the propagated error type must be compatible with its declared error type. The `Error` interface accepts concrete error types, and error subtypes may propagate to a compatible base type. An async function is checked against the result produced by its body after removing exactly one `Async<T>` callable wrapper. An explicitly nested `Async<Async<T>>` therefore leaves an `Async<T>` body result.

A `throw expr` statement is valid only when the current function body returns `Throw<T, E>`, and `expr` must be compatible with `E`. The built-in `Error` type accepts concrete error values, and an error subtype may be thrown into a compatible base error type. This applies to async functions after their single callable wrapper is removed. `Throw<T, E>` is a value and cannot itself be awaited. To propagate an async result, await the task first, then apply `?` to the resulting `Throw` value.

Inside `defer`, a failing `?` exits that cleanup body, skips its remaining statements, and leaves the function's pending return value unchanged. Other registered cleanups still run. A nested function or lambda has its own return type checks, including when it is declared inside a defer body.

A module may pair a synchronous top-level function with an `async fun` of the same name when their parameter and generic signatures match. Their result types may differ. A bare call selects the synchronous function. Writing `.await()` directly on the call selects the asynchronous function, then starts its task. Same-mode duplicate declarations are errors, and `main` cannot be paired. The same rule applies to methods on types and traits.

```frond
fun read(id: i32): str { "cached" }

async fun read(id: i32): Async<str> {
    "disk"
}

fun main(): void {
    val immediate = read(1)
    val deferred = read(1).await()
}
```

## Async selection

```ebnf
select_expr     = "select" "{" { select_arm [ "," ] } "}" ;
select_arm      = "timeout" "(" expression ")" "=>" expression
                | expression "=>" [ identifier "=>" ] expression ;
```

Receive arms are normally written as `ch.recv() => value => body`. Their event-source expression may also be a channel expression. Timeout durations are nanoseconds.

## Support boundaries

This reference documents parser syntax. The interpreter, type checker, and native backend have separate support boundaries. The native backend and Rust host share the language checker, while native lowering still has fewer supported AST forms and conversions. A program may pass parsing and type checking, then receive a native `FfiError` during lowering. The feature and memory regression suites exercise distinct execution paths, so a passing feature suite does not establish complete backend parity.

Integer overflow wraps to the operand width, including the minimum signed integer divided by `-1`. Integer division by zero, remainder by zero, and shifts beyond the operand width follow the same rules in the Rust host and native backend. A non-entry function whose result is `Throw<T, E>` returns `ArithmeticError` when `E` can accept it. Registered `defer` blocks run before that return. If the function has no compatible `Throw` result, or is an entry function, the process traps. See the [native compiler notes](frondc/README.md) for details.

Current semantic restrictions include rejecting explicit nested nullable types (`T??`), requiring `for` values to implement `Iterator`, and rejecting iteration over nullable elements because `null` marks the end of iteration. A fixed array annotation such as `i32[8]` requires a statically known value of exactly that length. A dynamically sized `i32[]` cannot satisfy a fixed-length annotation, while a fixed array can be used where `i32[]` is expected. Attributes and inline C blocks have builtin-module permission rules. See [the syntax and typing restrictions](../tests/BUG_REPORT.md#已知语法与类型限制) and the test suites for the current behavior.

To inspect each Rust-host compiler phase, use `frond debug --stage ast`, `frond debug --stage check`, and `frond run`. For native compilation, use `fronc check` before `fronc native`. `--emit-obj` exercises target code generation without invoking the linker. The native regression suite is listed in [frondc/README.md](frondc/README.md#代码布局).
