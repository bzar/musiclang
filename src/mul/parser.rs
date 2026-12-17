//! nom parser for MUL text (Step 6 of `plan.md`).
//!
//! A MUL file is a whitespace-separated sequence of expressions. Tokens are
//! either structural characters (`{` `}` `[` `]`) or *words*: the longest run
//! of characters that are neither whitespace nor structural, ending at a
//! comment start (`//` or `/*`) as well. The expression parser reads one
//! token, classifies it, and — if it is a function head — recursively reads
//! the single expression it wraps.
//!
//! # Comments
//!
//! `//` marks the rest of the line as a comment; `/* ... */` marks a block
//! comment (which may span lines; the first `*/` closes it, so block
//! comments do not nest). Comments are trivia: [`skip_trivia`] skips them
//! wherever whitespace is skipped, and an unterminated block comment is an
//! error.
//!
//! # `let` definitions (Step 1 of `functions-plan.md`)
//!
//! Top-level `let NAME PARAM* "=" expr` items define constants and functions
//! as pure syntactic sugar: bodies are recorded in a lexical [`Scope`] and
//! cloned with parse-time substitution at use sites (decision 1: substitution,
//! not evaluation). Word resolution order (1.2): a parameter of the binding
//! being defined (`Expr::Ref`, deferred), then a name in scope, then a
//! built-in, else an unknown-word error. A binding enters scope only after
//! its body parses (define-before-use, no recursion), and duplicate names are
//! rejected. The final [`Mul`] AST never contains [`Expr::Ref`] nodes.
//!
//! # Value parameters (plans/value-params-plan.md)
//!
//! A parameter may also accept a *value*: a raw word for a built-in head's
//! non-expression slot (`arp` degree, `inv` count, `vel` velocity, `tempo`
//! BPM) instead of an expression — `let f c1 c2 a = { arp c1 a arp c2 a }`.
//! The kind is inferred from the body's use: a raw-slot occurrence stores a
//! transient [`Slot::Ref`] placeholder, and the argument kinds are collected
//! when the body parses (a parameter used as both a value and an expression
//! is an error). At the call site a value argument is one raw word,
//! validated against the head slots the parameter feeds; a word naming a
//! parameter of the binding being defined forwards into it (resolved when
//! that binding is applied). Stored bodies never keep placeholders after
//! substitution — like [`Expr::Ref`], they are parse-time sugar only.
//!
//! # Repetition (`Nx a`)
//!
//! A word of digits followed by `x` (`3x`, `12x`) is a repetition head
//! (roadmap.md): `Nx a` desugars at parse time to a sequence of N copies of
//! `a` — `3x { 1 2 }` is `{ { 1 2 } { 1 2 } { 1 2 } }` — so the compiler
//! never sees repetition. The count may be more than one digit; `0x` wraps
//! nothing (an empty sequence).
//!
//! # Transposition (`<N a`, `>N a`, `<<N a`, `>>N a`)
//!
//! A word of `<`s or `>`s followed by a count is a transposition head
//! (roadmap.md): the count is part of the head word — semitones for `<`/`>`
//! (`<` down, `>` up), octaves of 12 semitones for `<<`/`>>` — and resolves
//! to the signed count the compiler wraps the inner expression in (`TRPO`).
//!
//! # Note durations
//!
//! Notes and chords carry an optional duration shorthand — a `/` and a
//! denominator, with an optional `.` for a dotted note (roadmap.md):
//! `1/4` is degree 1 with duration 1/4, `1_3_5/2` the chord `1_3_5` with
//! duration 1/2, and `3/8.` degree 3 with a dotted eighth (1/8 + 1/16). The
//! shorthand rides the literal into the MIL event, overriding the Duration
//! stack at render time.
//!
//! The duration *block* — pushing a Duration around a whole expression — is
//! the explicit `len` head: `len 1/4 { 1 2 3 }`. The fraction word is
//! `num/den`, optionally dotted (`len 1/4.` is a dotted quarter).
//!
//! Errors carry a message (nom 8 dropped `VerboseError`, so the parser uses
//! its own [`MulErr`] error type); positions are rendered via
//! [`crate::position`] in [`parse`].
//!
//! # The prelude (Steps 3–4 of `functions-plan.md`)
//!
//! [`parse_with_prelude`] seeds the scope from the built-in prelude
//! (`prelude.mul`, embedded with `include_str!`) before parsing user text:
//! the full chord/scale vocabulary (`chords_and_scales.md`) plus the degree
//! shorthands (`I`–`vii`) are `let` definitions over the `Scale`/`Chord`
//! primitives, available in every MUL file compiled through the CLI. The
//! base language has no built-in scale or chord tables — vocabulary words are
//! prelude names only. Prelude names are reserved — a user file redefining
//! one is an error. [`parse`] stays prelude-free as the pure test entry
//! point: it knows only the primitives.

use nom::{
    IResult,
    bytes::complete::tag,
    error::{ErrorKind, ParseError},
};

use crate::mil::{NoteDuration, Scale};

use super::{
    Arp, Chord, Context, Duration, Expr, Literal, Mul, NoteTok, Push, Slot, Transpose,
    letter_semitones,
};

/// Result of a MUL parse function: the remaining input and the parsed value,
/// or a [`MulErr`].
type PResult<'a, T> = IResult<&'a str, T, MulErr<'a>>;

/// A MUL parse error: the remaining input at the failure position plus a
/// human-readable message.
///
/// `input` is always a suffix of the source text, so the byte offset is
/// `text.len() - input.len()` (see [`format_error`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MulErr<'a> {
    /// The remaining input at the error position.
    pub input: &'a str,
    /// Human-readable message.
    pub message: String,
}

impl<'a> MulErr<'a> {
    /// An error at `input` with the given message.
    pub fn new(input: &'a str, message: impl Into<String>) -> MulErr<'a> {
        MulErr {
            input,
            message: message.into(),
        }
    }
}

impl<'a> ParseError<&'a str> for MulErr<'a> {
    fn from_error_kind(input: &'a str, _kind: ErrorKind) -> Self {
        // The only nom combinator used is `tag` (structural characters,
        // always present where they are called); `word` builds its own
        // error.
        MulErr::new(input, "unexpected input")
    }

    fn append(_input: &'a str, _kind: ErrorKind, other: Self) -> Self {
        other
    }
}

/// Parse MUL text into a [`Mul`] program.
pub fn parse(text: &str) -> Result<Mul, String> {
    let mut scope = Scope::default();
    let exprs = parse_inner(text, &mut scope)?;
    Ok(Mul::new(exprs))
}

/// The built-in prelude (Steps 3–4 of `functions-plan.md`): `let` definitions
/// loaded before every user file, covering the full chord/scale vocabulary of
/// `chords_and_scales.md` plus the degree shorthands (`I`–`vii`, as constants
/// over `M`/`m`). The vocabulary is pure prelude sugar over the `Scale`/`Chord`
/// primitives — the base language (and [`parse`]) has no scale or chord tables.
const PRELUDE: &str = include_str!("prelude.mul");

/// Parse MUL text with the prelude loaded: the prelude's `let` definitions
/// seed the scope, then the user text is parsed against it. Redefining a
/// prelude name is an error.
pub fn parse_with_prelude(text: &str) -> Result<Mul, String> {
    parse_with_prelude_multi(&[("", text)])
}

/// Parse several MUL sources in order against one shared scope (roadmap.md
/// multi-file processing): the prelude's `let` definitions seed the scope,
/// then each source is parsed in turn, so `let` bindings from earlier
/// sources are visible to later ones. The result is the combined program —
/// the concatenation of each source's top-level expressions.
///
/// Each source is a `(name, text)` pair; `name` appears only in error
/// messages, and only when several sources are parsed together (a single
/// source keeps the bare error). Duplicate names across sources are
/// rejected like any other duplicates, and prelude names stay reserved in
/// every source.
pub fn parse_with_prelude_multi(sources: &[(&str, &str)]) -> Result<Mul, String> {
    let mut scope = Scope::default();
    parse_inner(PRELUDE, &mut scope).map_err(|e| format!("prelude: {e}"))?;
    let multi = sources.len() > 1;
    let mut exprs = Vec::new();
    for (name, text) in sources {
        match parse_inner(text, &mut scope) {
            Ok(mut file_exprs) => exprs.append(&mut file_exprs),
            Err(err) => return Err(if multi { format!("{name}: {err}") } else { err }),
        }
    }
    Ok(Mul::new(exprs))
}

/// The top-level loop: `let` items define bindings and emit nothing;
/// everything else is parsed as an expression. `scope` accumulates the
/// definitions (shared by [`parse`] and [`parse_with_prelude`]).
fn parse_inner(text: &str, scope: &mut Scope) -> Result<Vec<Expr>, String> {
    let mut exprs = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        // Skip whitespace and comments between items; an unterminated block
        // comment is an error.
        rest = match skip_trivia(rest) {
            Ok(next) => next,
            Err(nom::Err::Error(e) | nom::Err::Failure(e)) => {
                return Err(format_error(text, e));
            }
            Err(nom::Err::Incomplete(_)) => {
                return Err("MUL parse error: unexpected end of input".to_string());
            }
        };
        if rest.is_empty() {
            break;
        }
        // A `let` item starts with the reserved word `let` (a whole word);
        // anything else is an expression.
        if matches!(word(rest), Ok((_, "let"))) {
            match let_item(rest, scope) {
                Ok((next, ())) => rest = next,
                Err(nom::Err::Error(e) | nom::Err::Failure(e)) => {
                    return Err(format_error(text, e));
                }
                Err(nom::Err::Incomplete(_)) => {
                    return Err("MUL parse error: unexpected end of input".to_string());
                }
            }
        } else {
            match expr(rest, scope, &[]) {
                Ok((next, e)) => {
                    exprs.push(e);
                    rest = next;
                }
                Err(nom::Err::Error(e) | nom::Err::Failure(e)) => {
                    return Err(format_error(text, e));
                }
                Err(nom::Err::Incomplete(_)) => {
                    return Err("MUL parse error: unexpected end of input".to_string());
                }
            }
        }
    }
    Ok(exprs)
}

/// Format a parse error with its byte offset, line/column, and a snippet.
fn format_error(text: &str, e: MulErr<'_>) -> String {
    let offset = text.len() - e.input.len();
    let end = (offset + 12).min(text.len());
    let snippet = String::from_utf8_lossy(&text.as_bytes()[offset..end]);
    let position = crate::position(text, offset);
    if snippet.is_empty() {
        format!(
            "MUL parse error at byte {offset} ({position}): {}",
            e.message
        )
    } else {
        format!(
            "MUL parse error at byte {offset} ({position}): {} near `{snippet}`",
            e.message
        )
    }
}

/// A `let` binding: a name, its parameters, and its fully-resolved body.
struct Binding {
    /// The defined name.
    name: String,
    /// Parameters in definition order, with their argument kinds (empty for
    /// a constant).
    params: Vec<ParamDef>,
    /// The parsed body. A constant's body contains no [`Expr::Ref`]s and no
    /// [`Slot::Ref`]s; a function's body contains only references to its own
    /// parameters — `Expr::Ref`s (invariant in functions-plan.md 1.2) and
    /// [`Slot::Ref`]s in value slots (invariant in value-params-plan.md).
    body: Expr,
}

/// A `let` parameter: its name and the kind of argument it accepts, inferred
/// from the body's use (plans/value-params-plan.md decision 1).
struct ParamDef {
    /// The parameter name.
    name: String,
    /// The argument kind.
    kind: ParamKind,
}

/// The kind of argument a `let` parameter accepts.
enum ParamKind {
    /// An expression argument (the default): substituted as an expression.
    Expr,
    /// A value argument: a raw word, validated against the head slots the
    /// parameter feeds (deduplicated, in first-seen order).
    Value(Vec<SlotKind>),
}

/// A built-in head's raw-word slot that accepts a value parameter (the
/// phase-1 integer slots of plans/value-params-plan.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlotKind {
    /// The degree word of `arp`.
    ArpDegree,
    /// The count word of `inv`.
    Inversion,
    /// The velocity word of `vel`.
    Velocity,
    /// The BPM word of `tempo`.
    Tempo,
}

impl SlotKind {
    /// Validate a call-site value token for this slot, with the head's own
    /// parse-time error message (plans/value-params-plan.md decision 4).
    fn validate(self, token: &str) -> Result<(), String> {
        match self {
            SlotKind::ArpDegree => match parse_signed_i16_word(token) {
                Some(0) => Err(ZERO_NOTE.to_string()),
                Some(_) => Ok(()),
                None => Err(format!("`arp` expects a degree (got `{token}`)")),
            },
            SlotKind::Inversion => parse_inversion_count(token)
                .map(|_| ())
                .ok_or_else(|| format!("`inv` expects a whole number (got `{token}`)")),
            SlotKind::Velocity => parse_velocity(token)
                .map(|_| ())
                .ok_or_else(|| format!("`vel` expects a velocity 0-127 (got `{token}`)")),
            SlotKind::Tempo => {
                if token.parse::<u16>().is_ok() {
                    Ok(())
                } else {
                    Err("`tempo` expects a number".to_string())
                }
            }
        }
    }
}

/// A parsed argument at a call site (plans/value-params-plan.md decision 3).
enum Arg<'a> {
    /// An expression argument.
    Expr(Expr),
    /// A value argument: the raw token text, plus the parameter of the
    /// binding being defined it forwards to (`Some`) — resolved when that
    /// binding is applied — or `None` for a literal token.
    Value {
        /// The raw word text at the call site.
        token: &'a str,
        /// The forwarded parameter name, when the token names one.
        forward: Option<String>,
    },
}

/// Lexical scope of `let` definitions, threaded through every parse function.
/// The binding being defined enters scope only after its body parses.
#[derive(Default)]
struct Scope {
    bindings: Vec<Binding>,
}

impl Scope {
    /// The binding for `name`, if defined (duplicates are rejected at
    /// definition time, so at most one matches).
    fn lookup(&self, name: &str) -> Option<&Binding> {
        self.bindings.iter().find(|b| b.name == name)
    }

    /// Record a definition. Callers check [`Scope::lookup`] first, so
    /// duplicates cannot reach this.
    fn define(&mut self, binding: Binding) {
        self.bindings.push(binding);
    }
}

/// Clone `body`, replacing each `Expr::Ref(p)` with the expression argument
/// bound to parameter `p` (structural substitution — functions-plan.md
/// decision 1) and each [`Slot::Ref`](Slot) with the value argument bound to
/// `p` (plans/value-params-plan.md decision 4): a literal token converts in
/// the slot's context (validated at the call site, so conversion cannot
/// fail), and a forwarded parameter defers as a `Slot::Ref` to the
/// forwarding binding's parameter, resolved when that binding is applied.
fn substitute<'a>(body: &Expr, params: &[ParamDef], args: &[Arg<'a>]) -> Expr {
    match body {
        Expr::Ref(name) => match params.iter().position(|p| p.name == *name) {
            Some(i) => match &args[i] {
                Arg::Expr(e) => e.clone(),
                // A parameter used as an expression is an expression
                // parameter: mixed use errors at definition time.
                Arg::Value { .. } => {
                    unreachable!("`{name}` is a value parameter, not an expression parameter")
                }
            },
            // Invariant (functions-plan.md 1.2): stored bodies only contain
            // `Ref`s to their own parameters.
            None => unreachable!("`{name}` is not a parameter of the applied binding"),
        },
        Expr::Sequence(exprs) => {
            Expr::Sequence(exprs.iter().map(|e| substitute(e, params, args)).collect())
        }
        Expr::Concurrent(exprs) => {
            Expr::Concurrent(exprs.iter().map(|e| substitute(e, params, args)).collect())
        }
        Expr::Chord(chord) => Expr::Chord(Chord {
            spec: chord.spec.clone(),
            inner: Box::new(substitute(&chord.inner, params, args)),
        }),
        Expr::Context(ctx) => Expr::Context(Context {
            pushes: ctx
                .pushes
                .iter()
                .map(|push| substitute_push(push, params, args))
                .collect(),
            inner: Box::new(substitute(&ctx.inner, params, args)),
        }),
        Expr::Arp(arp) => Expr::Arp(Arp {
            degree: resolve_slot(arp.degree.clone(), params, args, |token| {
                parse_signed_i16_word(token)
                    .expect("degree validated at the call site (value-params-plan)")
            }),
            inner: Box::new(substitute(&arp.inner, params, args)),
        }),
        Expr::Transpose(transpose) => Expr::Transpose(Transpose {
            semitones: transpose.semitones,
            inner: Box::new(substitute(&transpose.inner, params, args)),
        }),
        Expr::Literal(_) => body.clone(),
    }
}

/// Substitute one push's value slot (see [`substitute`]).
fn substitute_push<'a>(push: &Push, params: &[ParamDef], args: &[Arg<'a>]) -> Push {
    match push {
        Push::Tempo(slot) => Push::Tempo(resolve_slot(slot.clone(), params, args, |token| {
            token
                .parse()
                .expect("tempo validated at the call site (value-params-plan)")
        })),
        Push::Inversion(slot) => {
            Push::Inversion(resolve_slot(slot.clone(), params, args, |token| {
                parse_inversion_count(token)
                    .expect("inversion validated at the call site (value-params-plan)")
            }))
        }
        Push::Velocity(slot) => Push::Velocity(resolve_slot(slot.clone(), params, args, |token| {
            parse_velocity(token).expect("velocity validated at the call site (value-params-plan)")
        })),
        other => other.clone(),
    }
}

/// Resolve one value slot: a [`Slot::Ref`] becomes the value argument bound
/// to its parameter — a forwarded parameter defers as a `Slot::Ref` to the
/// forwarding binding's parameter; a literal token converts with `convert`.
/// A [`Slot::Value`] passes through unchanged.
fn resolve_slot<T>(
    slot: Slot<T>,
    params: &[ParamDef],
    args: &[Arg],
    convert: impl FnOnce(&str) -> T,
) -> Slot<T> {
    let Slot::Ref(name) = slot else {
        return slot;
    };
    let Some(i) = params.iter().position(|p| p.name == name) else {
        // Invariant (value-params-plan.md): stored bodies only contain value
        // references to their own parameters.
        return Slot::Ref(name);
    };
    match &args[i] {
        Arg::Value {
            forward: Some(param),
            ..
        } => Slot::Ref(param.clone()),
        Arg::Value {
            token,
            forward: None,
        } => Slot::Value(convert(token)),
        Arg::Expr(_) => {
            unreachable!("`{name}` is an expression parameter, not a value parameter")
        }
    }
}

/// Parse a `let` item: `let NAME PARAM* "=" expr` (grammar in
/// functions-plan.md 1.1). The body is one expression, parsed with the
/// parameters in scope; the binding enters scope only afterwards
/// (define-before-use, no recursion). The item itself emits nothing.
fn let_item<'a>(input: &'a str, scope: &mut Scope) -> PResult<'a, ()> {
    // The reserved word `let` (peeked by the caller).
    let (input, _) = word(input)?;
    // The defined name.
    let name_start = skip_trivia(input)?;
    let (input, name) = match word(name_start) {
        Ok(ok) => ok,
        Err(_) => {
            return Err(nom::Err::Failure(MulErr::new(
                name_start,
                "`let` expects a name",
            )));
        }
    };
    validate_name(name, name_start)?;
    if scope.lookup(name).is_some() {
        return Err(nom::Err::Failure(MulErr::new(
            name_start,
            format!("`{name}` is already defined"),
        )));
    }
    // Parameters up to `=`.
    let mut params = Vec::new();
    let mut rest = skip_trivia(input)?;
    loop {
        if let Some(after) = rest.strip_prefix('=') {
            rest = after;
            break;
        }
        match word(rest) {
            Ok((next, p)) => {
                validate_name(p, rest)?;
                params.push(p.to_string());
                rest = skip_trivia(next)?;
            }
            Err(_) => return Err(nom::Err::Failure(MulErr::new(rest, "`let` expects `=`"))),
        }
    }
    // The body, with the parameters in scope (they shadow all outer names).
    let (rest, body) = expr(rest, scope, &params)?;
    // The argument kind of each parameter, inferred from the body's use
    // (plans/value-params-plan.md decision 1).
    let params = collect_params(&params, &body, name_start)?;
    scope.define(Binding {
        name: name.to_string(),
        params,
        body,
    });
    Ok((rest, ()))
}

/// Infer each parameter's argument kind from the body's use: a parameter
/// referenced at expression positions ([`Expr::Ref`]) is an [`ParamKind::Expr`],
/// one referenced in a raw-word slot ([`Slot::Ref`]) is a [`ParamKind::Value`]
/// feeding those slots. A parameter used in both positions is an error.
/// Unused parameters default to expression kind (a call site parses an
/// expression for them, harmlessly). `at` positions the mixed-use error.
fn collect_params<'a>(
    params: &[String],
    body: &Expr,
    at: &'a str,
) -> Result<Vec<ParamDef>, nom::Err<MulErr<'a>>> {
    // Per parameter: seen at expression position, and the value slots it feeds.
    let mut uses: Vec<(bool, Vec<SlotKind>)> = params.iter().map(|_| (false, Vec::new())).collect();
    collect_uses(body, params, &mut uses);
    params
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let (expr_used, slots) = &uses[i];
            if *expr_used && !slots.is_empty() {
                return Err(nom::Err::Failure(MulErr::new(
                    at,
                    format!("parameter `{name}` is used as both a value and an expression"),
                )));
            }
            Ok(ParamDef {
                name: name.clone(),
                kind: if *expr_used || slots.is_empty() {
                    ParamKind::Expr
                } else {
                    ParamKind::Value(slots.clone())
                },
            })
        })
        .collect()
}

/// Walk a body, marking each parameter reference against `uses` (indexed
/// like `params`). References to names outside `params` cannot occur in a
/// stored body (functions-plan.md 1.2 / value-params-plan.md invariants) and
/// are skipped.
fn collect_uses(body: &Expr, params: &[String], uses: &mut [(bool, Vec<SlotKind>)]) {
    // Mark one parameter reference: `expr` for an expression position,
    // `Some(slot)` for a raw-word slot.
    fn mark(
        name: &str,
        params: &[String],
        uses: &mut [(bool, Vec<SlotKind>)],
        slot: Option<SlotKind>,
    ) {
        let Some(i) = params.iter().position(|p| p == name) else {
            return;
        };
        let (expr_used, slots) = &mut uses[i];
        match slot {
            None => *expr_used = true,
            Some(slot) => {
                if !slots.contains(&slot) {
                    slots.push(slot);
                }
            }
        }
    }
    match body {
        Expr::Ref(name) => mark(name, params, uses, None),
        Expr::Sequence(exprs) | Expr::Concurrent(exprs) => {
            for e in exprs {
                collect_uses(e, params, uses);
            }
        }
        Expr::Chord(chord) => collect_uses(&chord.inner, params, uses),
        Expr::Context(ctx) => {
            for push in &ctx.pushes {
                match push {
                    Push::Tempo(Slot::Ref(name)) => mark(name, params, uses, Some(SlotKind::Tempo)),
                    Push::Inversion(Slot::Ref(name)) => {
                        mark(name, params, uses, Some(SlotKind::Inversion))
                    }
                    Push::Velocity(Slot::Ref(name)) => {
                        mark(name, params, uses, Some(SlotKind::Velocity))
                    }
                    _ => {}
                }
            }
            collect_uses(&ctx.inner, params, uses);
        }
        Expr::Arp(arp) => {
            if let Slot::Ref(name) = &arp.degree {
                mark(name, params, uses, Some(SlotKind::ArpDegree));
            }
            collect_uses(&arp.inner, params, uses);
        }
        Expr::Transpose(transpose) => collect_uses(&transpose.inner, params, uses),
        Expr::Literal(_) => {}
    }
}

/// Validate a `let` name or parameter: it must start with an ASCII letter or
/// `_`, and `let` is reserved (`=` cannot start a word, so it is invalid
/// automatically). Names are case-sensitive.
fn validate_name<'a>(name: &str, at: &'a str) -> Result<(), nom::Err<MulErr<'a>>> {
    let valid = name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name != "let";
    if valid {
        Ok(())
    } else {
        Err(nom::Err::Failure(MulErr::new(
            at,
            format!("invalid name `{name}`"),
        )))
    }
}

/// Skip leading whitespace (spaces, tabs, newlines, ...).
fn skip_ws(input: &str) -> &str {
    let idx = input
        .char_indices()
        .find(|(_, c)| !c.is_whitespace())
        .map(|(i, _)| i)
        .unwrap_or(input.len());
    &input[idx..]
}

/// Skip leading whitespace and comments: `//` to the end of the line, and
/// `/* ... */` blocks (which may span lines; the first `*/` closes the
/// comment). An unterminated block comment is an unrecoverable error.
fn skip_trivia<'a>(input: &'a str) -> Result<&'a str, nom::Err<MulErr<'a>>> {
    let mut rest = skip_ws(input);
    loop {
        if let Some(after) = rest.strip_prefix("//") {
            // A line comment runs to the end of the line (the newline is
            // plain whitespace from here on).
            rest = match after.find('\n') {
                Some(nl) => &after[nl..],
                None => "",
            };
        } else if let Some(after) = rest.strip_prefix("/*") {
            match after.find("*/") {
                Some(pos) => rest = &after[pos + 2..],
                None => {
                    return Err(nom::Err::Failure(MulErr::new(
                        rest,
                        "unterminated block comment",
                    )));
                }
            }
        } else {
            return Ok(rest);
        }
        rest = skip_ws(rest);
    }
}

/// Parse one expression. `scope` holds the `let` bindings in scope; `params`
/// are the parameters of the binding whose body is being parsed (empty at the
/// top level).
fn expr<'a>(input: &'a str, scope: &Scope, params: &[String]) -> PResult<'a, Expr> {
    let input = skip_trivia(input)?;
    if input.starts_with('{') {
        sequence(input, scope, params)
    } else if input.starts_with('[') {
        concurrent(input, scope, params)
    } else {
        word_expr(input, scope, params)
    }
}

/// Parse a `{ ... }` sequence of expressions.
fn sequence<'a>(input: &'a str, scope: &Scope, params: &[String]) -> PResult<'a, Expr> {
    let (input, _) = tag::<&str, &'a str, MulErr<'a>>("{")(input)?;
    let mut exprs = Vec::new();
    let mut rest = input;
    loop {
        rest = skip_trivia(rest)?;
        if let Some(after) = rest.strip_prefix('}') {
            rest = after;
            break;
        }
        match expr(rest, scope, params) {
            Ok((next, e)) => {
                exprs.push(e);
                rest = next;
            }
            Err(e) => return Err(e),
        }
    }
    Ok((rest, Expr::Sequence(exprs)))
}

/// Parse a `[ ... ]` concurrent block; each expression gets its own track.
fn concurrent<'a>(input: &'a str, scope: &Scope, params: &[String]) -> PResult<'a, Expr> {
    let (input, _) = tag::<&str, &'a str, MulErr<'a>>("[")(input)?;
    let mut exprs = Vec::new();
    let mut rest = input;
    loop {
        rest = skip_trivia(rest)?;
        if let Some(after) = rest.strip_prefix(']') {
            rest = after;
            break;
        }
        match expr(rest, scope, params) {
            Ok((next, e)) => {
                exprs.push(e);
                rest = next;
            }
            Err(e) => return Err(e),
        }
    }
    Ok((rest, Expr::Concurrent(exprs)))
}

/// Read a word token and turn it into an expression.
///
/// Resolution order (functions-plan.md 1.2): a parameter of the binding being
/// defined, then a `let` binding in scope, then a built-in word, else an
/// unknown-word error.
fn word_expr<'a>(input: &'a str, scope: &Scope, params: &[String]) -> PResult<'a, Expr> {
    let word_start = input;
    let (input, w) = word(input)?;
    if w == "let" {
        return Err(nom::Err::Failure(MulErr::new(
            word_start,
            "`let` is only allowed at the top level",
        )));
    }
    // 1. Parameter of the binding currently being defined: emit a deferred
    //    reference (the argument is unknown until the call site). Parameters
    //    are leaves, not heads: they never consume a following expression.
    if params.iter().any(|p| p == w) {
        return Ok((input, Expr::Ref(w.to_string())));
    }
    // 2. A `let` binding in scope.
    if let Some(binding) = scope.lookup(w) {
        return apply_binding(w, binding, input, scope, params, word_start);
    }
    // 3. Built-in word.
    match classify_word(w) {
        Some(WordKind::Note(tok, duration)) => Ok((input, note_expr(tok, duration))),
        Some(WordKind::ChordNotes(toks, duration)) => Ok((input, notes_expr(toks, duration))),
        Some(WordKind::Pause(duration)) => Ok((input, pause_expr(duration))),
        // `Scale`/`Chord` (Step 2 of functions-plan.md): the spec is a raw
        // word (not an expression), then exactly one wrapped expression.
        // `Scale` desugars to a scale-push context at parse time; `Chord`
        // becomes a chord expression over the semitone spec.
        Some(WordKind::Scale) => {
            let (input, scale) = scale_spec(input)?;
            let (input, inner) = head_arg(input, scope, params, w)?;
            Ok((input, context_expr(vec![Push::Scale(scale)], inner)))
        }
        Some(WordKind::ChordSpec) => {
            let (input, tones) = chord_spec(input)?;
            let (input, inner) = head_arg(input, scope, params, w)?;
            Ok((input, chord_expr(tones, inner)))
        }
        // `inv N a` (roadmap.md): the count word is a raw signed integer
        // (not an expression), then exactly one wrapped expression. Compiles
        // like any context: push Inversion N around `a`, pop after.
        Some(WordKind::Inv) => {
            let count_start = skip_trivia(input)?;
            let (input, num) = match word(count_start) {
                Ok(ok) => ok,
                Err(_) => {
                    return Err(nom::Err::Failure(MulErr::new(
                        count_start,
                        "`inv` expects a whole number",
                    )));
                }
            };
            // A value parameter of the binding being defined defers (a
            // `Slot::Ref` placeholder, validated at the call site).
            let inversion = if params.iter().any(|p| p == num) {
                Slot::Ref(num.to_string())
            } else {
                match parse_inversion_count(num) {
                    Some(count) => Slot::Value(count),
                    None => {
                        return Err(nom::Err::Failure(MulErr::new(
                            count_start,
                            format!("`inv` expects a whole number (got `{num}`)"),
                        )));
                    }
                }
            };
            let (input, inner) = head_arg(input, scope, params, w)?;
            Ok((input, context_expr(vec![Push::Inversion(inversion)], inner)))
        }
        // `arp N a` (roadmap.md): the degree word is a raw signed integer
        // (not an expression), then exactly one wrapped expression. Compiles
        // to `ARP <degree> a POP Inversion POP Chord POP Scale`: the degree
        // is a MUL note degree, shifted down by one like every positive
        // note.
        Some(WordKind::Arp) => {
            let degree_start = skip_trivia(input)?;
            let (input, num) = match word(degree_start) {
                Ok(ok) => ok,
                Err(_) => {
                    return Err(nom::Err::Failure(MulErr::new(
                        degree_start,
                        "`arp` expects a degree",
                    )));
                }
            };
            // A value parameter of the binding being defined defers: the
            // degree is a `Slot::Ref` placeholder, validated at the call
            // site (plans/value-params-plan.md).
            let degree = if params.iter().any(|p| p == num) {
                Slot::Ref(num.to_string())
            } else {
                match parse_signed_i16_word(num) {
                    Some(0) => {
                        return Err(nom::Err::Failure(MulErr::new(
                            degree_start,
                            ZERO_NOTE.to_string(),
                        )));
                    }
                    Some(degree) => Slot::Value(degree),
                    None => {
                        return Err(nom::Err::Failure(MulErr::new(
                            degree_start,
                            format!("`arp` expects a degree (got `{num}`)"),
                        )));
                    }
                }
            };
            let (input, inner) = head_arg(input, scope, params, w)?;
            Ok((
                input,
                Expr::Arp(Arp {
                    degree,
                    inner: Box::new(inner),
                }),
            ))
        }
        // `<N a`, `>N a`, `<<N a`, `>>N a` (roadmap.md): transposition
        // heads. The count is part of the head word — semitones for `<`/`>`,
        // octaves (12 semitones each) for `<<`/`>>` — and the direction is
        // the sign; exactly one wrapped expression follows. Compiles to
        // `TRPO <semitones> a POP Tonic POP Octave`.
        Some(WordKind::Transpose(semitones)) => {
            let Some(semitones) = semitones else {
                return Err(nom::Err::Failure(MulErr::new(
                    word_start,
                    format!(
                        "`{w}` is not a transposition head: expected `<N`, `>N`, `<<N` or `>>N`"
                    ),
                )));
            };
            let (input, inner) = head_arg(input, scope, params, w)?;
            Ok((
                input,
                Expr::Transpose(Transpose {
                    semitones,
                    inner: Box::new(inner),
                }),
            ))
        }
        // Repetition (`Nx a`, roadmap.md): desugars at parse time to a
        // sequence of N copies of the wrapped expression — `3x { 1 2 }` is
        // `{ { 1 2 } { 1 2 } { 1 2 } }`. `0x` wraps nothing.
        Some(WordKind::Repeat(count)) => {
            let (input, inner) = head_arg(input, scope, params, w)?;
            Ok((input, Expr::Sequence(vec![inner; count as usize])))
        }
        Some(WordKind::Tempo) => {
            let input = skip_trivia(input)?;
            let tempo_start = input;
            let (input, num) = word(input)?;
            // A value parameter of the binding being defined defers (a
            // `Slot::Ref` placeholder, validated at the call site).
            let tempo = if params.iter().any(|p| p == num) {
                Slot::Ref(num.to_string())
            } else {
                match num.parse() {
                    Ok(t) => Slot::Value(t),
                    Err(_) => {
                        return Err(nom::Err::Failure(MulErr::new(
                            tempo_start,
                            "`tempo` expects a number",
                        )));
                    }
                }
            };
            let (input, inner) = head_arg(input, scope, params, w)?;
            Ok((input, context_expr(vec![Push::Tempo(tempo)], inner)))
        }
        // `Instrument N a` / `Instrument B/N a`: the program number — or a
        // `bank/program` pair (plans/channel-fix-plan.md: bank 128 is the GM
        // percussion bank) — is a raw word (not an expression), then exactly
        // one wrapped expression. Compiles like any context: push Instrument
        // around `a`, pop after.
        Some(WordKind::Instrument) => {
            let input = skip_trivia(input)?;
            let number_start = input;
            let (input, num) = word(input)?;
            let Some((bank, program)) = parse_instrument_number(num) else {
                return Err(nom::Err::Failure(MulErr::new(
                    number_start,
                    "`Instrument` expects a program number or a `bank/program` pair",
                )));
            };
            let (input, inner) = head_arg(input, scope, params, w)?;
            Ok((
                input,
                context_expr(vec![Push::Instrument { bank, program }], inner),
            ))
        }
        // `len 1/4 a` (roadmap.md): the duration block head — a fraction
        // word (`num/den`, optionally dotted) follows, then exactly one
        // wrapped expression. Compiles like any context: push the duration
        // around `a`, pop after. (The bare `1/4 a` form is gone: `1/4` is
        // now a note with its own duration shorthand.)
        Some(WordKind::Len) => {
            let fraction_start = skip_trivia(input)?;
            let (input, fraction) = match word(fraction_start) {
                Ok(ok) => ok,
                Err(_) => {
                    return Err(nom::Err::Failure(MulErr::new(
                        fraction_start,
                        "`len` expects a duration fraction",
                    )));
                }
            };
            let duration = match parse_duration_fraction(fraction) {
                Some(duration) => duration,
                None => {
                    return Err(nom::Err::Failure(MulErr::new(
                        fraction_start,
                        format!("`len` expects a duration fraction (got `{fraction}`)"),
                    )));
                }
            };
            let (input, inner) = head_arg(input, scope, params, w)?;
            Ok((input, context_expr(vec![Push::Duration(duration)], inner)))
        }
        // `vel N a` (roadmap.md): the velocity word is a raw unsigned
        // integer 0–127 (not an expression), then exactly one wrapped
        // expression. Compiles like any context: push Velocity N around
        // `a`, pop after.
        Some(WordKind::Vel) => {
            let velocity_start = skip_trivia(input)?;
            let (input, num) = match word(velocity_start) {
                Ok(ok) => ok,
                Err(_) => {
                    return Err(nom::Err::Failure(MulErr::new(
                        velocity_start,
                        "`vel` expects a velocity",
                    )));
                }
            };
            // A value parameter of the binding being defined defers (a
            // `Slot::Ref` placeholder, validated at the call site).
            let velocity = if params.iter().any(|p| p == num) {
                Slot::Ref(num.to_string())
            } else {
                match parse_velocity(num) {
                    Some(velocity) => Slot::Value(velocity),
                    None => {
                        return Err(nom::Err::Failure(MulErr::new(
                            velocity_start,
                            format!("`vel` expects a velocity 0-127 (got `{num}`)"),
                        )));
                    }
                }
            };
            let (input, inner) = head_arg(input, scope, params, w)?;
            Ok((input, context_expr(vec![Push::Velocity(velocity)], inner)))
        }
        Some(WordKind::Pitch { tonic, octave }) => {
            let mut pushes = vec![Push::Tonic(tonic)];
            if let Some(oct) = octave {
                pushes.push(Push::Octave(oct));
            }
            let (input, inner) = head_arg(input, scope, params, w)?;
            Ok((input, context_expr(pushes, inner)))
        }
        // 4. Unknown word — or the zeroth note, which does not exist in MUL.
        None => Err(nom::Err::Failure(MulErr::new(
            word_start,
            if is_zero_note(w) {
                ZERO_NOTE.to_string()
            } else {
                format!("unknown word `{w}`")
            },
        ))),
    }
}

/// Parse the single expression a built-in head wraps. A missing or malformed
/// expression is an unrecoverable failure with a readable message, so a
/// call-site arity check (see [`apply_binding`]) never swallows it as a
/// missing argument.
fn head_arg<'a>(input: &'a str, scope: &Scope, params: &[String], head: &str) -> PResult<'a, Expr> {
    match expr(input, scope, params) {
        Ok(ok) => Ok(ok),
        Err(nom::Err::Failure(e)) => Err(nom::Err::Failure(e)),
        Err(_) => Err(nom::Err::Failure(MulErr::new(
            input,
            format!("`{head}` expects an expression"),
        ))),
    }
}

/// Apply a scope binding: a constant (arity 0) clones its body in place —
/// constant references never consume a following expression; a function
/// (arity n >= 1) parses the next n arguments — one per parameter, per the
/// parameter's kind (plans/value-params-plan.md decision 3): an expression
/// parameter consumes one expression (decision 3 of functions-plan.md: `foo
/// 1 3` with `foo` arity 1 means argument `1`, then `3` is a separate
/// expression), a value parameter consumes one raw word, validated against
/// the head slots the parameter feeds (or forwarded when the word names a
/// parameter of the binding being defined) — and substitutes them through a
/// clone of the body.
fn apply_binding<'a>(
    name: &str,
    binding: &Binding,
    input: &'a str,
    scope: &Scope,
    params: &[String],
    word_start: &'a str,
) -> PResult<'a, Expr> {
    if binding.params.is_empty() {
        return Ok((input, binding.body.clone()));
    }
    let mut args = Vec::with_capacity(binding.params.len());
    let mut rest = input;
    for param in &binding.params {
        match &param.kind {
            ParamKind::Expr => match expr(rest, scope, params) {
                Ok((next, e)) => {
                    args.push(Arg::Expr(e));
                    rest = next;
                }
                // A real error inside an argument (unknown word, `let` in a
                // block, ...) propagates; only a missing expression becomes an
                // arity error.
                Err(nom::Err::Failure(e)) => return Err(nom::Err::Failure(e)),
                Err(_) => {
                    let n = binding.params.len();
                    let plural = if n == 1 { "" } else { "s" };
                    return Err(nom::Err::Failure(MulErr::new(
                        word_start,
                        format!("`{name}` expects {n} argument{plural}"),
                    )));
                }
            },
            ParamKind::Value(slots) => {
                let value_start = skip_trivia(rest)?;
                let (next, token) = match word(value_start) {
                    Ok(ok) => ok,
                    Err(_) => {
                        return Err(nom::Err::Failure(MulErr::new(
                            value_start,
                            format!("`{name}`'s parameter `{}` expects a value", param.name),
                        )));
                    }
                };
                // A word naming a parameter of the binding being defined
                // forwards: the value is resolved when that binding is
                // applied, so no validation here (decision 4).
                let forward = params.iter().find(|p| *p == token).cloned();
                if forward.is_none() {
                    for slot in slots {
                        if let Err(message) = slot.validate(token) {
                            return Err(nom::Err::Failure(MulErr::new(value_start, message)));
                        }
                    }
                }
                args.push(Arg::Value { token, forward });
                rest = next;
            }
        }
    }
    Ok((rest, substitute(&binding.body, &binding.params, &args)))
}

/// Read one word: the longest run of characters that are neither whitespace
/// nor a structural character, ending at a comment start (`//` or `/*`) as
/// well — a comment may begin right after a word (`1// two` is the note `1`
/// with a line comment). A lone `/` is an ordinary word character (duration
/// shorthands like `1/4`), so only `//` and `/*` end the word.
fn word<'a>(input: &'a str) -> PResult<'a, &'a str> {
    let end = input
        .char_indices()
        .find(|(i, c)| {
            c.is_whitespace()
                || matches!(c, '{' | '}' | '[' | ']')
                || (*c == '/'
                    && matches!(
                        input[i + 1..].chars().next(),
                        Some('/') | Some('*')
                    ))
        })
        .map(|(i, _)| i)
        .unwrap_or(input.len());
    if end == 0 {
        return Err(nom::Err::Error(MulErr::new(input, "expected an expression")));
    }
    Ok((&input[end..], &input[..end]))
}

/// The kind of a word token.
enum WordKind {
    /// A note, with its optional duration shorthand (`1/4`, roadmap.md).
    Note(NoteTok, Option<NoteDuration>),
    /// A `_` chord, with its optional duration shorthand (`1_3_5/2`).
    ChordNotes(Vec<NoteTok>, Option<NoteDuration>),
    /// `Scale` — the `_`-joined semitone spec word follows (Step 2 of
    /// functions-plan.md; chord-like notation, roadmap.md).
    Scale,
    /// `Chord` — the `_`-joined semitone spec word follows.
    ChordSpec,
    /// `inv` — a signed inversion count word follows (`inv N a`, roadmap.md):
    /// N is pushed to the Inversion stack around `a`.
    Inv,
    /// `arp` — a signed degree word follows (`arp N a`, roadmap.md): a chord
    /// scale is derived from the Nth degree of the current scale and opened
    /// around `a`.
    Arp,
    /// `<N`, `>N`, `<<N`, `>>N` — transposition heads (roadmap.md): the
    /// word carries the direction and count (semitones for `<`/`>`, octaves
    /// for `<<`/`>>`), resolved to a signed semitone count; `None` is a
    /// misshapen word (`<`, `<x`, `>>>3`) that errors at the head.
    Transpose(Option<i16>),
    /// `Nx` — a repetition count (`3x`, `12x`): the following expression is
    /// repeated N times (roadmap.md).
    Repeat(u16),
    Tempo,
    /// `Instrument` — a program number or `bank/program` pair word follows
    /// (`Instrument N a`, `Instrument B/N a`): the instrument is pushed to
    /// the Instrument stack around `a`.
    Instrument,
    /// `len` — a duration fraction word follows (`len 1/4 a`, roadmap.md):
    /// the fraction is pushed to the Duration stack around `a`.
    Len,
    /// `vel` — an unsigned velocity word follows (`vel N a`, roadmap.md):
    /// N (0–127) is pushed to the Velocity stack around `a`.
    Vel,
    Pitch {
        tonic: u8,
        octave: Option<u8>,
    },
    /// `-` — a pause, optionally with its own `/den[.]` duration shorthand
    /// (`-/4`, `-/4.`).
    Pause(Option<NoteDuration>),
}

/// Classify a word token into a [`WordKind`], or `None` if it is not a
/// complete expression (yet) or is malformed.
///
/// The base language knows only the primitives: `Scale`/`Chord` heads,
/// `Instrument`, `len`, `inv`, `arp`, `vel`, repetition counts (`3x`),
/// `tempo`, pitch names, notes (with `/den[.]` duration shorthands), and
/// pause. The chord and scale vocabulary (`M`, `m7`, `dorian`, `I`, ...) is
/// prelude sugar resolved against the scope before this runs, so it never
/// appears here.
///
/// Checks are ordered so that longer keywords win over shorter, overlapping
/// forms (`Scale`/`Chord` before a pitch name starting with `C`).
fn classify_word(w: &str) -> Option<WordKind> {
    // The `tempo` keyword (case-insensitive); its number is read next.
    if w.eq_ignore_ascii_case("tempo") {
        return Some(WordKind::Tempo);
    }
    // `Scale`/`Chord`/`inv`/`arp`/`Instrument`/`len`/`vel` (case-sensitive,
    // Step 2 of functions-plan.md and roadmap.md); their spec/count/degree/
    // number/fraction/velocity word is read next, as a raw word. Checked
    // before pitch names so a `C`-initial word is not mistaken for a pitch
    // (and `arp` is not mistaken for one starting with `A`).
    match w {
        "Scale" => return Some(WordKind::Scale),
        "Chord" => return Some(WordKind::ChordSpec),
        "inv" => return Some(WordKind::Inv),
        "arp" => return Some(WordKind::Arp),
        "Instrument" => return Some(WordKind::Instrument),
        "len" => return Some(WordKind::Len),
        "vel" => return Some(WordKind::Vel),
        _ => {}
    }
    let first = w.chars().next()?;
    // Transposition heads (roadmap.md): `<N`, `>N`, `<<N`, `>>N`. The count
    // is part of the head word (no sign — the symbol is the direction); any
    // misshapen word (`<`, `<x`, `>>>3`) still classifies as a transposition
    // so the head can report a dedicated error.
    if first == '<' || first == '>' {
        return Some(WordKind::Transpose(parse_transpose_count(w)));
    }
    // Pitch names (start with a pitch letter, e.g. `C4`, `A#4`, `G`).
    if letter_semitones(first).is_some() {
        let (tonic, octave) = parse_pitch_name(w)?;
        return Some(WordKind::Pitch { tonic, octave });
    }
    // Digit-starting words: notes and `_` chords (each with an optional
    // `/den[.]` duration shorthand, roadmap.md), repetition counts (`3x`,
    // `12x`), or plain notes. A leading `-` before a digit marks a negative
    // note (`-1` is the note before the tonic); the word `-` alone is the
    // pause, checked below.
    if first.is_ascii_digit()
        || (first == '-' && w.as_bytes().get(1).is_some_and(u8::is_ascii_digit))
    {
        // A trailing `/den[.]` is the note's own duration shorthand:
        // `1/4` is degree 1 with duration 1/4, `1_3_5/2` a chord with
        // duration 1/2, `3/8.` a dotted eighth.
        if let Some((base, duration)) = split_note_duration(w) {
            if base.contains('_') {
                return Some(WordKind::ChordNotes(
                    parse_chord_notes(base)?,
                    Some(duration),
                ));
            }
            return Some(WordKind::Note(parse_note(base)?, Some(duration)));
        }
        if w.contains('_') {
            return Some(WordKind::ChordNotes(parse_chord_notes(w)?, None));
        }
        if let Some(count) = parse_repeat_count(w) {
            return Some(WordKind::Repeat(count));
        }
        return Some(WordKind::Note(parse_note(w)?, None));
    }
    // Pause: the bare `-`, or `-` with its own `/den[.]` duration
    // shorthand (`-/4`, `-/4.`) — the same suffix as a note's.
    if w == "-" {
        return Some(WordKind::Pause(None));
    }
    if let Some((base, duration)) = split_note_duration(w)
        && base == "-"
    {
        return Some(WordKind::Pause(Some(duration)));
    }
    None
}

/// The error message for the zeroth note: MUL counts from 1, so `0` does
/// not exist (`-1` is the note before the tonic instead).
const ZERO_NOTE: &str =
    "note `0` does not exist: MUL notes are 1-based (`1` is the tonic, `-1` the note before it)";

/// Whether `w` is note-shaped (a plain note or a `_` chord, with optional
/// accidentals and a `/den[.]` duration shorthand) and names the zeroth
/// degree somewhere. MUL counts from 1: there is no zeroth note, so `0` (and
/// `0` inside a chord, or under a shorthand like `0/4`) is a dedicated error
/// rather than an unknown word. Repetition heads (`0x`) never match.
fn is_zero_note(w: &str) -> bool {
    if w == "-" {
        return false;
    }
    // A duration shorthand is a note with its own duration: the zeroth
    // check applies to its note part.
    let base = split_note_duration(w).map_or(w, |(base, _)| base);
    if base.contains('/') || parse_repeat_count(base).is_some() {
        return false;
    }
    let parts: Vec<&str> = if base.contains('_') {
        base.split('_').collect()
    } else {
        vec![base]
    };
    parts.iter().any(|part| {
        let digits = part.strip_prefix('-').unwrap_or(part);
        let digits: String = digits.chars().take_while(|c| c.is_ascii_digit()).collect();
        !digits.is_empty() && digits.chars().all(|c| c == '0')
    })
}

/// Parse a `_`-joined chord: each `_`-separated part is a note.
fn parse_chord_notes(w: &str) -> Option<Vec<NoteTok>> {
    w.split('_').map(parse_note).collect()
}

/// Split the trailing duration shorthand off a note-shaped word: the
/// `/den[.]` suffix (roadmap.md) and the word part before it. `None` when
/// the word carries no well-formed shorthand — a `/` that does not start a
/// `/den[.]` suffix leaves the whole word note-shaped (and malformed).
fn split_note_duration(w: &str) -> Option<(&str, NoteDuration)> {
    let slash = w.find('/')?;
    let rest = &w[slash + 1..]; // `/` is one byte, so this is a boundary.
    let (digits, dotted) = match rest.strip_suffix('.') {
        Some(digits) => (digits, true),
        None => (rest, false),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((&w[..slash], NoteDuration::new(digits.parse().ok()?, dotted)))
}

/// Parse a `len` duration fraction: `num/den`, optionally dotted (`1/4.` is
/// 1/4 + 1/8 = 3/8 of a whole note; roadmap.md). The dot folds into the
/// fraction (three halves); values that overflow `u16` are no fraction.
fn parse_duration_fraction(w: &str) -> Option<Duration> {
    let (text, dotted) = match w.strip_suffix('.') {
        Some(text) => (text, true),
        None => (w, false),
    };
    let mut parts = text.split('/');
    let num: u32 = parts.next()?.parse().ok()?;
    let den: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None; // More than one `/`.
    }
    let (num, den) = if dotted {
        (num.checked_mul(3)?, den.checked_mul(2)?)
    } else {
        (num, den)
    };
    Some(Duration::new(
        u16::try_from(num).ok()?,
        u16::try_from(den).ok()?,
    ))
}

/// Parse an `Instrument` number word: a program number (bank 0), or a
/// `bank/program` pair with exactly one `/` — the bank up to the SoundFont
/// 14-bit maximum ([`crate::mil::MAX_BANK`], so the rendered bank-select
/// CC0 always fits 7 bits), the program a MIDI program number (u8).
fn parse_instrument_number(w: &str) -> Option<(u16, u8)> {
    let mut parts = w.split('/');
    let first = parts.next()?;
    let program_text = match parts.next() {
        None => {
            // Program only: bank 0 (the plain `Instrument N` form).
            let program: u8 = first.parse().ok()?;
            return Some((0, program));
        }
        Some(program) => program,
    };
    if parts.next().is_some() {
        return None; // More than one `/`.
    }
    let bank: u16 = first.parse().ok()?;
    if bank > crate::mil::MAX_BANK {
        return None;
    }
    Some((bank, program_text.parse().ok()?))
}

/// Parse a repetition count word: one or more ASCII digits followed by a
/// lowercase `x` (`3x`, `12x`; roadmap.md). `0x` is a valid count (repeating
/// zero times wraps nothing); a word that does not fit the form — or a count
/// too large for a `u16` — is not a repetition word.
fn parse_repeat_count(w: &str) -> Option<u16> {
    let digits = w.strip_suffix('x')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Parse an inversion count word: an optional `-` (a negative inversion moves
/// the highest chord tone down; roadmap.md) followed by one or more ASCII
/// digits, in `i16` range. `0` is a valid count (the identity inversion).
fn parse_inversion_count(w: &str) -> Option<i16> {
    parse_signed_i16_word(w)
}

/// Parse a velocity word: one or more ASCII digits in the MIDI range 0–127
/// (roadmap.md). A negative, out-of-range, or non-numeric word is no
/// velocity.
fn parse_velocity(w: &str) -> Option<u8> {
    if w.is_empty() || !w.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let velocity: u16 = w.parse().ok()?;
    (velocity <= u16::from(crate::mil::MAX_VELOCITY)).then_some(velocity as u8)
}

/// Parse a signed whole-number word: an optional `-` followed by one or more
/// ASCII digits, in `i16` range. Shared by inversion counts and chord-spec
/// tones.
fn parse_signed_i16_word(w: &str) -> Option<i16> {
    let (negative, digits) = match w.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, w),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let magnitude: i32 = digits.parse().ok()?;
    let signed = if negative { -magnitude } else { magnitude };
    i16::try_from(signed).ok()
}

/// Parse a transposition head word (roadmap.md): `<N` / `>N` (N semitones,
/// `<` down, `>` up) or `<<N` / `>>N` (N octaves of 12 semitones). The
/// count is one or more ASCII digits — no sign: the symbol is the
/// direction — and the signed result must fit the MIL `TRPO` count (`i16`).
/// `None` is a misshapen word (`<`, `<x`, `<>3`, `>>>3`, out of range).
fn parse_transpose_count(w: &str) -> Option<i16> {
    let up = w.starts_with('>');
    let mark = if up { '>' } else { '<' };
    let marks = w.chars().take_while(|&c| c == mark).count();
    if marks > 2 {
        return None;
    }
    let digits = &w[marks..];
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let count: i32 = digits.parse().ok()?;
    // `<<`/`>>` are octave counts: an octave is unconditionally 12 semitones.
    let magnitude = if marks == 2 {
        count.checked_mul(12)?
    } else {
        count
    };
    if magnitude > i16::MAX as i32 {
        return None;
    }
    Some(if up { magnitude } else { -magnitude } as i16)
}

/// Parse a pitch name: a pitch letter, optional `#`/`b` accidentals, and an
/// optional octave. Returns the tonic (semitone 0–11) and the octave, if given.
///
/// The accidental sum is reduced mod 12, so `Cb` wraps to 11 (B) and `B#` to 0
/// (C). Accidentals must precede the octave (`C#4`, not `C4#`).
fn parse_pitch_name(w: &str) -> Option<(u8, Option<u8>)> {
    let mut chars = w.chars();
    let base = letter_semitones(chars.next()?)?;
    let mut accidental: i32 = 0;
    let mut octave_str = String::new();
    let mut seen_octave = false;
    for c in chars {
        if c.is_ascii_digit() {
            seen_octave = true;
            octave_str.push(c);
        } else if !seen_octave && (c == '#' || c == 'b') {
            accidental += if c == '#' { 1 } else { -1 };
        } else {
            return None;
        }
    }
    let tonic = (i32::from(base) + accidental).rem_euclid(12) as u8;
    let octave = if octave_str.is_empty() {
        None
    } else {
        Some(octave_str.parse().ok()?)
    };
    Some((tonic, octave))
}

/// Parse a single note: an optional leading `-`, 1-based degree digits,
/// then `#`/`b` accidentals.
///
/// MUL counts notes from 1 — there is no zeroth note: positive degrees
/// count up from the tonic, negative degrees count down from it (`-1` is
/// the note before the tonic, wrapping into preceding octaves). The degree
/// must fit an `i16` (MIL scale indices are `i16`); `0`, `-0`, and
/// malformed words are not notes.
fn parse_note(w: &str) -> Option<NoteTok> {
    let (negative, rest) = match w.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, w),
    };
    let mut chars = rest.chars().peekable();
    let mut degree_str = String::new();
    while let Some(&c) = chars.peek() {
        if c.is_ascii_digit() {
            degree_str.push(c);
            chars.next();
        } else {
            break;
        }
    }
    if degree_str.is_empty() || degree_str.bytes().all(|b| b == b'0') {
        return None;
    }
    let magnitude: u32 = degree_str.parse().ok()?;
    if magnitude > i16::MAX as u32 {
        return None;
    }
    let degree = if negative {
        -(magnitude as i16)
    } else {
        magnitude as i16
    };
    let mut accidental: i8 = 0;
    for c in chars {
        match c {
            '#' => accidental = accidental.checked_add(1)?,
            'b' => accidental = accidental.checked_sub(1)?,
            _ => return None,
        }
    }
    Some(NoteTok { degree, accidental })
}

/// Read the `_`-joined semitone spec word after `Scale` and validate it with
/// [`Scale::from_spec`] (any non-empty length; the same chord-like notation
/// as `Chord`'s spec — see roadmap.md). The error points at the spec word.
fn scale_spec<'a>(input: &'a str) -> PResult<'a, Scale> {
    let spec_start = skip_trivia(input)?;
    let (input, spec) = match word(spec_start) {
        Ok(ok) => ok,
        Err(_) => {
            return Err(nom::Err::Failure(MulErr::new(
                spec_start,
                "`Scale` expects a semitone spec",
            )));
        }
    };
    match Scale::from_spec(spec) {
        Some(scale) => Ok((input, scale)),
        None => Err(nom::Err::Failure(MulErr::new(
            spec_start,
            format!("invalid scale spec `{spec}`"),
        ))),
    }
}

/// Read the `_`-joined semitone spec word after `Chord`: each `_`-separated
/// part is a signed semitone offset from the root (`0` is the root itself,
/// negative tones sit below it). The error points at the spec word.
fn chord_spec<'a>(input: &'a str) -> PResult<'a, Vec<i16>> {
    let spec_start = skip_trivia(input)?;
    let (input, spec) = match word(spec_start) {
        Ok(ok) => ok,
        Err(_) => {
            return Err(nom::Err::Failure(MulErr::new(
                spec_start,
                "`Chord` expects a semitone spec",
            )));
        }
    };
    match parse_chord_tones(spec) {
        Some(tones) => Ok((input, tones)),
        None => Err(nom::Err::Failure(MulErr::new(
            spec_start,
            format!("invalid chord spec `{spec}`"),
        ))),
    }
}

/// Parse a `_`-joined chord spec: each `_`-separated part is a signed
/// semitone offset from the root.
fn parse_chord_tones(spec: &str) -> Option<Vec<i16>> {
    spec.split('_').map(parse_signed_i16_word).collect()
}

fn note_expr(tok: NoteTok, duration: Option<NoteDuration>) -> Expr {
    Expr::Literal(Literal::Notes(vec![tok], duration))
}

fn notes_expr(toks: Vec<NoteTok>, duration: Option<NoteDuration>) -> Expr {
    Expr::Literal(Literal::Notes(toks, duration))
}

fn chord_expr(spec: Vec<i16>, inner: Expr) -> Expr {
    Expr::Chord(Chord {
        spec,
        inner: Box::new(inner),
    })
}

fn context_expr(pushes: Vec<Push>, inner: Expr) -> Expr {
    Expr::Context(Context {
        pushes,
        inner: Box::new(inner),
    })
}

fn pause_expr(duration: Option<NoteDuration>) -> Expr {
    Expr::Literal(Literal::Pause(duration))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mil::Scale;
    use crate::mul::{Arp, Chord, Context, Duration, Expr, Literal, NoteTok, Push};

    #[test]
    fn parses_a_single_note() {
        let mul = parse("1").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Literal(Literal::Notes(
                vec![NoteTok {
                    degree: 1,
                    accidental: 0
                }],
                None
            ))]
        );
    }

    #[test]
    fn parses_a_pause() {
        let mul = parse("-").unwrap();
        assert_eq!(mul.exprs(), &[Expr::Literal(Literal::Pause(None))]);
    }

    #[test]
    fn parses_pause_durations() {
        // `-/4` is a pause with its own quarter-note duration, `-/4.` a
        // dotted one (1/4 + 1/8) — the same `/den[.]` shorthand as a note.
        let mul = parse("- -/4 -/4.").unwrap();
        assert_eq!(
            mul.exprs(),
            &[
                Expr::Literal(Literal::Pause(None)),
                Expr::Literal(Literal::Pause(Some(NoteDuration::new(4, false)))),
                Expr::Literal(Literal::Pause(Some(NoteDuration::new(4, true)))),
            ]
        );
        // A malformed shorthand is not a pause (nor anything else).
        assert!(parse("-/").is_err());
        assert!(parse("-/x").is_err());
    }

    #[test]
    fn parses_note_accidentals() {
        let mul = parse("3b 4# 5## 6bb").unwrap();
        assert_eq!(
            mul.exprs(),
            &[note(3, -1), note(4, 1), note(5, 2), note(6, -2),]
        );
    }

    #[test]
    fn parses_negative_notes() {
        // `-1` is the first scale note before the tonic (B3 in C4 major),
        // `-3` is G3: negative degrees count down from the tonic into the
        // preceding octaves. The parser keeps them as-is; the compiler maps
        // them to the same negative MIL indices.
        let mul = parse("-1 -3").unwrap();
        assert_eq!(mul.exprs(), &[note(-1, 0), note(-3, 0)]);
        // With accidentals, and inside `_` chords.
        let mul = parse("-1b 3#_-7").unwrap();
        assert_eq!(
            mul.exprs(),
            &[
                note(-1, -1),
                Expr::Literal(Literal::Notes(vec![n(3, 1), n(-7, 0)], None)),
            ]
        );
        // The degree must fit i16, like MIL indices.
        assert!(parse("-32768").is_err()); // i16::MIN is unreachable: magnitudes cap at i16::MAX
        assert!(parse("-32767").is_ok());
        assert!(parse("32768").is_err());
    }

    #[test]
    fn rejects_zero_notes() {
        // MUL counts from 1: there is no zeroth note (`-1` is the note
        // before the tonic instead). The error is dedicated, not
        // "unknown word".
        let err = parse("0").unwrap_err();
        assert!(err.contains("does not exist"), "{err}");
        assert!(parse("-0").is_err());
        assert!(parse("0b").is_err());
        assert!(parse("1_0_5").is_err());
        let err = parse("1_0_5").unwrap_err();
        assert!(err.contains("does not exist"), "{err}");
        // (`Chord` specs are a different notation: semitone offsets, where
        // `0` is the root itself — see `parses_a_chord_spec_head`.)
        // Repetition heads (`0x`) and the pause (`-`) are not notes.
        assert!(parse("0x 1").is_ok());
        assert!(parse("-").is_ok());
        // A duration shorthand is a note with its own duration: `0/4` is
        // the zeroth note with a shorthand, the same dedicated error. A
        // zero *duration* block is `len 0/4 a` (the fraction is a raw
        // `num/den` word there, so a zero numerator is fine).
        let err = parse("0/4").unwrap_err();
        assert!(err.contains("does not exist"), "{err}");
        assert!(parse("len 0/4 1").is_ok());
    }

    #[test]
    fn parses_a_run_of_notes() {
        let mul = parse("1 3 5").unwrap();
        assert_eq!(mul.exprs(), &[note(1, 0), note(3, 0), note(5, 0)]);
    }

    #[test]
    fn parses_chord_notes() {
        let mul = parse("1_3_5").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Literal(Literal::Notes(
                vec![
                    NoteTok {
                        degree: 1,
                        accidental: 0
                    },
                    NoteTok {
                        degree: 3,
                        accidental: 0
                    },
                    NoteTok {
                        degree: 5,
                        accidental: 0
                    },
                ],
                None
            ))]
        );
    }

    #[test]
    fn parses_chord_notes_with_accidentals() {
        let mul = parse("1_3b_5").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Literal(Literal::Notes(
                vec![
                    NoteTok {
                        degree: 1,
                        accidental: 0
                    },
                    NoteTok {
                        degree: 3,
                        accidental: -1
                    },
                    NoteTok {
                        degree: 5,
                        accidental: 0
                    },
                ],
                None
            ))]
        );
    }

    #[test]
    fn parses_a_major_degree_as_a_chord() {
        // `I` is a prelude constant over `M 1`: a major triad on degree 1.
        let mul = parse_with_prelude("I").unwrap();
        assert_eq!(mul.exprs(), &[chord(major_spec(), note(1, 0))]);
    }

    #[test]
    fn parses_a_minor_degree_as_a_chord() {
        // `ii` is a prelude constant over `m 2`: a minor triad on degree 2.
        let mul = parse_with_prelude("ii").unwrap();
        assert_eq!(mul.exprs(), &[chord(minor_spec(), note(2, 0))]);
    }

    #[test]
    fn parses_a_brace_sequence() {
        let mul = parse("{ 1 3 5 }").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Sequence(vec![note(1, 0), note(3, 0), note(5, 0)])]
        );
    }

    #[test]
    fn parses_a_bracket_concurrent_block() {
        let mul = parse("[ 1 3 5 ]").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Concurrent(vec![note(1, 0), note(3, 0), note(5, 0)])]
        );
    }

    #[test]
    fn parses_nested_sequences() {
        let mul = parse("{ 1 { 2 3 } 4 }").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Sequence(vec![
                note(1, 0),
                Expr::Sequence(vec![note(2, 0), note(3, 0)]),
                note(4, 0),
            ])]
        );
    }

    #[test]
    fn parses_a_chord_name_wrapping_a_sequence() {
        // M7 { 1 4 5 1 } — `M7` is a prelude definition over `Chord 0_4_7_11`.
        let mul = parse_with_prelude("M7 { 1 4 5 1 }").unwrap();
        assert_eq!(
            mul.exprs(),
            &[chord(
                maj7_spec(),
                Expr::Sequence(vec![note(1, 0), note(4, 0), note(5, 0), note(1, 0)]),
            )]
        );
    }

    #[test]
    fn parses_a_scale_wrapping_a_sequence() {
        // dorian { 1 3 5 } — `dorian` is a prelude definition over
        // `Scale 0_2_3_5_7_9_10`, desugaring to a scale-push context.
        let mul = parse_with_prelude("dorian { 1 3 5 }").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Context(Context {
                pushes: vec![Push::Scale(Scale::from_spec("0_2_3_5_7_9_10").unwrap())],
                inner: Box::new(Expr::Sequence(vec![note(1, 0), note(3, 0), note(5, 0)])),
            })]
        );
    }

    #[test]
    fn parses_a_scale_wrapping_a_single_note() {
        // major 1
        let mul = parse_with_prelude("major 1").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Context(Context {
                pushes: vec![Push::Scale(Scale::from_spec("0_2_4_5_7_9_11").unwrap())],
                inner: Box::new(note(1, 0)),
            })]
        );
    }

    #[test]
    fn parses_len_wrapping_a_note() {
        // len 1/2 3 — the duration block head (roadmap.md): the fraction
        // word is pushed to the Duration stack around the wrapped note.
        let mul = parse("len 1/2 3").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Context(Context {
                pushes: vec![Push::Duration(Duration::new(1, 2))],
                inner: Box::new(note(3, 0)),
            })]
        );
        // The fraction may carry a numerator and a dot (a dotted fraction
        // folds into three halves: `1/4.` is 1/4 + 1/8 = 3/8).
        let mul = parse("len 3/8 1").unwrap();
        match &mul.exprs()[0] {
            Expr::Context(c) => {
                assert_eq!(c.pushes, vec![Push::Duration(Duration::new(3, 8))]);
            }
            other => panic!("expected a context, got {other:?}"),
        }
        let mul = parse("len 1/4. 1").unwrap();
        match &mul.exprs()[0] {
            Expr::Context(c) => {
                assert_eq!(c.pushes, vec![Push::Duration(Duration::new(3, 8))]);
            }
            other => panic!("expected a context, got {other:?}"),
        }
    }

    #[test]
    fn parses_note_duration_shorthands() {
        // roadmap.md: `1/4` is degree 1 with duration 1/4, `1_3_5/2` a chord
        // with duration 1/2, `3/8.` degree 3 with a dotted eighth. The
        // shorthand rides the literal, not a context.
        let mul = parse("1/4").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Literal(Literal::Notes(
                vec![n(1, 0)],
                Some(NoteDuration::new(4, false))
            ))]
        );
        let mul = parse("1_3_5/2").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Literal(Literal::Notes(
                vec![n(1, 0), n(3, 0), n(5, 0)],
                Some(NoteDuration::new(2, false))
            ))]
        );
        let mul = parse("3/8.").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Literal(Literal::Notes(
                vec![n(3, 0)],
                Some(NoteDuration::new(8, true))
            ))]
        );
        // Accidentals come before the shorthand; negative degrees carry it
        // too; and the shorthand never eats a following expression.
        let mul = parse("3b/4 -1/2").unwrap();
        assert_eq!(
            mul.exprs(),
            &[
                Expr::Literal(Literal::Notes(
                    vec![n(3, -1)],
                    Some(NoteDuration::new(4, false))
                )),
                Expr::Literal(Literal::Notes(
                    vec![n(-1, 0)],
                    Some(NoteDuration::new(2, false))
                )),
            ]
        );
        // A shorthand word is a note, so it composes inside heads.
        let mul = parse_with_prelude("M 1/4").unwrap();
        match &mul.exprs()[0] {
            Expr::Chord(c) => {
                assert_eq!(c.spec, vec![0, 4, 7]);
                assert_eq!(
                    *c.inner,
                    Expr::Literal(Literal::Notes(
                        vec![n(1, 0)],
                        Some(NoteDuration::new(4, false))
                    ))
                );
            }
            other => panic!("expected a chord, got {other:?}"),
        }
    }

    #[test]
    fn parses_tempo_wrapping_a_sequence() {
        // tempo 60 { 1 - }
        let mul = parse("tempo 60 { 1 - }").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Context(Context {
                pushes: vec![Push::Tempo(Slot::Value(60))],
                inner: Box::new(Expr::Sequence(vec![
                    note(1, 0),
                    Expr::Literal(Literal::Pause(None)),
                ])),
            })]
        );
    }

    #[test]
    fn parses_instrument_wrapping_a_sequence() {
        // Instrument 5 { 1 2 } — the shape the soundfont extraction emits
        // inside its `let` bodies (`let X a = Instrument 5 a`).
        let mul = parse("Instrument 5 { 1 2 }").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Context(Context {
                pushes: vec![Push::Instrument {
                    bank: 0,
                    program: 5,
                }],
                inner: Box::new(Expr::Sequence(vec![note(1, 0), note(2, 0)])),
            })]
        );
        // The keyword is case-sensitive, like `Scale`, `Chord`, and `inv`.
        assert!(parse("instrument 5 1").is_err());
        assert!(parse("INSTRUMENT 5 1").is_err());
    }

    #[test]
    fn parses_instrument_bank_program_pairs() {
        // `Instrument B/N a`: bank B, program N (plans/channel-fix-plan.md: the
        // bank-128 form selects the GM/SF2 percussion bank).
        let mul = parse("Instrument 128/0 1").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Context(Context {
                pushes: vec![Push::Instrument {
                    bank: 128,
                    program: 0,
                }],
                inner: Box::new(note(1, 0)),
            })]
        );
        // The 14-bit bank maximum is inclusive; an explicit bank 0 matches
        // the plain form.
        assert!(parse("Instrument 16383/127 1").is_ok());
        assert_eq!(
            parse("Instrument 0/42 1").unwrap().exprs(),
            parse("Instrument 42 1").unwrap().exprs()
        );
    }

    #[test]
    fn rejects_bad_instrument() {
        // The program number is required and must fit a u8 (MIDI programs
        // are 0-127; the MIL value is a u8).
        assert!(parse("Instrument").is_err());
        assert!(parse("Instrument { 1 }").is_err());
        assert!(parse("Instrument abc 1").is_err());
        assert!(parse("Instrument -1 1").is_err());
        assert!(parse("Instrument 256 1").is_err());
        assert!(parse("Instrument 255 1").is_ok());
        // The pair form: exactly one `/`, bank up to the 14-bit maximum,
        // program a u8.
        assert!(parse("Instrument 1/2/3 1").is_err());
        assert!(parse("Instrument 16384/0 1").is_err());
        assert!(parse("Instrument 128/256 1").is_err());
        assert!(parse("Instrument /5 1").is_err());
        assert!(parse("Instrument 5/ 1").is_err());
        assert!(parse("Instrument 128/ 1").is_err());
    }

    #[test]
    fn parses_a_pitch_name_with_octave() {
        // F5 1
        let mul = parse("F5 1").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Context(Context {
                pushes: vec![Push::Tonic(5), Push::Octave(5)],
                inner: Box::new(note(1, 0)),
            })]
        );
    }

    #[test]
    fn parses_a_pitch_name_without_octave() {
        // G 1
        let mul = parse("G 1").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Context(Context {
                pushes: vec![Push::Tonic(7)],
                inner: Box::new(note(1, 0)),
            })]
        );
    }

    #[test]
    fn parses_a_sharp_pitch_name() {
        // A#4 1
        let mul = parse("A#4 1").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Context(Context {
                pushes: vec![Push::Tonic(10), Push::Octave(4)],
                inner: Box::new(note(1, 0)),
            })]
        );
    }

    #[test]
    fn parses_a_flat_pitch_name() {
        // Bb3 1
        let mul = parse("Bb3 1").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Context(Context {
                pushes: vec![Push::Tonic(10), Push::Octave(3)],
                inner: Box::new(note(1, 0)),
            })]
        );
    }

    #[test]
    fn parses_the_spec_dorian_example() {
        let text = "\
dorian F5 tempo 60 len 1/4 {
  1 1 1 3 2 2 2 4 3 3 2 2 1/2
}
";
        let mul = parse_with_prelude(text).unwrap();
        // Inside the braces the trailing `1/2` is a note with its own
        // duration shorthand; the outer heads nest right-associatively.
        let inner = Expr::Sequence(vec![
            note(1, 0),
            note(1, 0),
            note(1, 0),
            note(3, 0),
            note(2, 0),
            note(2, 0),
            note(2, 0),
            note(4, 0),
            note(3, 0),
            note(3, 0),
            note(2, 0),
            note(2, 0),
            Expr::Literal(Literal::Notes(
                vec![n(1, 0)],
                Some(NoteDuration::new(2, false)),
            )),
        ]);
        let expected = Expr::Context(Context {
            pushes: vec![Push::Scale(Scale::from_spec("0_2_3_5_7_9_10").unwrap())],
            inner: Box::new(Expr::Context(Context {
                pushes: vec![Push::Tonic(5), Push::Octave(5)],
                inner: Box::new(Expr::Context(Context {
                    pushes: vec![Push::Tempo(Slot::Value(60))],
                    inner: Box::new(Expr::Context(Context {
                        pushes: vec![Push::Duration(Duration::new(1, 4))],
                        inner: Box::new(inner),
                    })),
                })),
            })),
        });
        assert_eq!(mul.exprs(), &[expected]);
    }

    #[test]
    fn parses_the_spec_g_major_example() {
        let text = "\
G major {
  1 3 5
}
";
        let mul = parse_with_prelude(text).unwrap();
        // `G` (tonic, no octave) wraps `major { 1 3 5 }`.
        let expected = Expr::Context(Context {
            pushes: vec![Push::Tonic(7)],
            inner: Box::new(Expr::Context(Context {
                pushes: vec![Push::Scale(Scale::from_spec("0_2_4_5_7_9_11").unwrap())],
                inner: Box::new(Expr::Sequence(vec![note(1, 0), note(3, 0), note(5, 0)])),
            })),
        });
        assert_eq!(mul.exprs(), &[expected]);
    }

    #[test]
    fn parses_the_spec_concurrent_example() {
        let text = "\
[
  C4 len 1/4 { 1 1 4 4 5 5 4 - 4 4 3 3 2 2 1 - }
  C3 len 1/2 { I   ii  iii ii  iii ii  I   ii  }
]
";
        // `I`/`ii` are prelude constants (major/minor triads on the degree).
        let mul = parse_with_prelude(text).unwrap();
        let seq1 = Expr::Sequence(vec![
            note(1, 0),
            note(1, 0),
            note(4, 0),
            note(4, 0),
            note(5, 0),
            note(5, 0),
            note(4, 0),
            Expr::Literal(Literal::Pause(None)),
            note(4, 0),
            note(4, 0),
            note(3, 0),
            note(3, 0),
            note(2, 0),
            note(2, 0),
            note(1, 0),
            Expr::Literal(Literal::Pause(None)),
        ]);
        let expr1 = Expr::Context(Context {
            pushes: vec![Push::Tonic(0), Push::Octave(4)],
            inner: Box::new(Expr::Context(Context {
                pushes: vec![Push::Duration(Duration::new(1, 4))],
                inner: Box::new(seq1),
            })),
        });
        let seq2 = Expr::Sequence(vec![
            major(1),
            minor(2),
            minor(3),
            minor(2),
            minor(3),
            minor(2),
            major(1),
            minor(2),
        ]);
        let expr2 = Expr::Context(Context {
            pushes: vec![Push::Tonic(0), Push::Octave(3)],
            inner: Box::new(Expr::Context(Context {
                pushes: vec![Push::Duration(Duration::new(1, 2))],
                inner: Box::new(seq2),
            })),
        });
        let expected = Expr::Concurrent(vec![expr1, expr2]);
        assert_eq!(mul.exprs(), &[expected]);
    }

    #[test]
    fn accepts_empty_input() {
        assert!(parse("").unwrap().exprs().is_empty());
        assert!(parse("   \n\t  \n").unwrap().exprs().is_empty());
    }

    // -- Comments -------------------------------------------------------------

    #[test]
    fn line_comments_run_to_end_of_line() {
        // `//` marks the rest of the line as a comment.
        let mul = parse("1 // first\n3 5 // last").unwrap();
        assert_eq!(mul.exprs(), &[note(1, 0), note(3, 0), note(5, 0)]);
        // A comment may begin right after a word (no separating whitespace).
        let mul = parse("1//first\n3//last").unwrap();
        assert_eq!(mul.exprs(), &[note(1, 0), note(3, 0)]);
        // At the end of input, with no trailing newline.
        let mul = parse("1 // done").unwrap();
        assert_eq!(mul.exprs(), &[note(1, 0)]);
    }

    #[test]
    fn block_comments_may_span_lines() {
        let mul = parse("1 /* one */ 3 /* two\nthree */ 5").unwrap();
        assert_eq!(mul.exprs(), &[note(1, 0), note(3, 0), note(5, 0)]);
        // The first `*/` closes the comment; block comments do not nest.
        let mul = parse("1 /* outer /* inner */ 3").unwrap();
        assert_eq!(mul.exprs(), &[note(1, 0), note(3, 0)]);
        // A comment may begin right after a word.
        let mul = parse("1/*one*/3").unwrap();
        assert_eq!(mul.exprs(), &[note(1, 0), note(3, 0)]);
    }

    #[test]
    fn comments_are_trivia_everywhere_whitespace_is() {
        // A comment-only file is an empty program.
        assert!(parse("// nothing\n/* here\nneither */").unwrap().exprs().is_empty());
        // Between a head and its raw word / wrapped expression.
        assert_eq!(
            parse("inv /* c */ 1 1").unwrap().exprs(),
            parse("inv 1 1").unwrap().exprs()
        );
        assert_eq!(
            parse("tempo // c\n60 1").unwrap().exprs(),
            parse("tempo 60 1").unwrap().exprs()
        );
        assert_eq!(
            parse("Scale 0_2_4_5_7_9_11 /* c */ 1").unwrap().exprs(),
            parse("Scale 0_2_4_5_7_9_11 1").unwrap().exprs()
        );
        // Inside blocks, and around `let` items.
        assert_eq!(
            parse("{ 1 /* c */ 3 }").unwrap().exprs(),
            parse("{ 1 3 }").unwrap().exprs()
        );
        assert_eq!(
            parse("let /* c */ q = 1 // trailing\nq").unwrap().exprs(),
            parse("let q = 1\nq").unwrap().exprs()
        );
        // Duration shorthands are unaffected: a lone `/` is an ordinary
        // word character, only `//` and `/*` start comments.
        assert_eq!(
            parse("1/4 -/4 1_3_5/2").unwrap().exprs(),
            parse("1/4 -/4 1_3_5/2").unwrap().exprs()
        );
        assert!(parse("len 1/4 1").is_ok());
    }

    #[test]
    fn rejects_unterminated_block_comments() {
        let err = parse("1 /* open").unwrap_err();
        assert!(err.contains("unterminated block comment"), "{err}");
        let err = parse("/* open\nmore").unwrap_err();
        assert!(err.contains("unterminated block comment"), "{err}");
        // A closed block comment followed by an open one still errors.
        assert!(parse("/* ok */ /* open").is_err());
    }

    #[test]
    fn rejects_unknown_tokens() {
        assert!(parse("xyz").is_err());
        assert!(parse("1 xyz 3").is_err());
        assert!(parse("1 3 5 }").is_err());
        assert!(parse("1 3 5 ]").is_err());
    }

    #[test]
    fn rejects_unmatched_or_mismatched_brackets() {
        assert!(parse("{ 1 3 5").is_err()); // missing `}`
        assert!(parse("[ 1 3 5").is_err()); // missing `]`
        assert!(parse("{ 1 ]").is_err()); // mismatched
        assert!(parse("[ 1 }").is_err()); // mismatched
        assert!(parse("}").is_err()); // stray closer
        assert!(parse("]").is_err()); // stray closer
    }

    #[test]
    fn rejects_a_head_with_no_argument() {
        // Built-in heads; prelude names error the same way (see
        // `prelude_heads_need_an_argument`). `1/4` is no longer a head —
        // it is a note with its own duration — so the duration block head
        // `len` stands in for it here.
        assert!(parse("Scale 0_2_4_7_9").is_err());
        assert!(parse("Chord 1_3").is_err());
        assert!(parse("len 1/4").is_err());
        assert!(parse("F5").is_err());
        assert!(parse("tempo 60").is_err());
    }

    #[test]
    fn rejects_bad_tempo() {
        assert!(parse("tempo").is_err());
        assert!(parse("tempo { 1 }").is_err());
        assert!(parse("tempo abc 1").is_err());
    }

    #[test]
    fn rejects_malformed_pitch_names() {
        assert!(parse("C4b 1").is_err()); // accidental after octave
        assert!(parse("Cx 1").is_err()); // not a pitch letter pattern
    }

    #[test]
    fn rejects_malformed_fractions() {
        // Note duration shorthands: only `/` + digits + optional `.`.
        assert!(parse("1/4/5").is_err()); // more than one `/`
        assert!(parse("1/ 1").is_err()); // empty denominator
        assert!(parse("1/").is_err()); // empty denominator
        assert!(parse("/4 1").is_err()); // no note before the slash
        assert!(parse("1/x").is_err()); // not digits
        assert!(parse("1/4..").is_err()); // one dot at most
        assert!(parse("1/70000").is_err()); // denominator fits u16
        assert!(parse("3x/4 1").is_err()); // repetition heads take no shorthand
        // `len` fractions: `num/den`, optionally dotted.
        assert!(parse("len").is_err());
        assert!(parse("len 1").is_err()); // no fraction
        assert!(parse("len abc 1").is_err());
        assert!(parse("len -1/4 1").is_err()); // unsigned
        assert!(parse("len 1/4/5 1").is_err()); // more than one `/`
        assert!(parse("len 70000/1 1").is_err()); // numerator fits u16
    }

    // -- `let` definitions (Step 1 of functions-plan.md) --------------------

    #[test]
    fn let_items_emit_nothing() {
        // A file of only `let`s has no music expressions.
        assert!(parse("let q = { 1 3 5 }").unwrap().exprs().is_empty());
    }

    #[test]
    fn let_constant_substitutes_in_place() {
        let mul = parse("let q = { 1 3 5 }\nq").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Sequence(vec![note(1, 0), note(3, 0), note(5, 0)])]
        );
    }

    #[test]
    fn let_constants_do_not_eat_following_expressions() {
        // `let c = 1` then `c 2`: the constant reference never consumes; both
        // literals are ordinary siblings.
        let mul = parse("let c = 1\nc 2").unwrap();
        assert_eq!(mul.exprs(), &[note(1, 0), note(2, 0)]);
    }

    #[test]
    fn let_function_applies_its_argument() {
        let mul = parse_with_prelude("let f a = M7 a\nf 1").unwrap();
        assert_eq!(mul.exprs(), &[chord(maj7_spec(), note(1, 0))]);
    }

    #[test]
    fn let_function_arity_two_reuses_parameters() {
        let mul = parse("let g a b = { a b a }\ng 1 2").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Sequence(vec![note(1, 0), note(2, 0), note(1, 0)])]
        );
    }

    #[test]
    fn let_parameter_inside_nested_heads() {
        // `let f a = dorian M7 a` + `f 1`: the parameter lands inside two
        // nested prelude definitions (a scale context around a chord).
        let mul = parse_with_prelude("let f a = dorian M7 a\nf 1").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Context(Context {
                pushes: vec![Push::Scale(Scale::from_spec("0_2_3_5_7_9_10").unwrap())],
                inner: Box::new(chord(maj7_spec(), note(1, 0))),
            })]
        );
    }

    #[test]
    fn let_head_shaped_bodies() {
        // `let f a = dorian a` + `f { 1 3 }`.
        let mul = parse_with_prelude("let f a = dorian a\nf { 1 3 }").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Context(Context {
                pushes: vec![Push::Scale(Scale::from_spec("0_2_3_5_7_9_10").unwrap())],
                inner: Box::new(Expr::Sequence(vec![note(1, 0), note(3, 0)])),
            })]
        );
        // `let f a = M7 a` + `f 1`.
        let mul = parse_with_prelude("let f a = M7 a\nf 1").unwrap();
        assert_eq!(mul.exprs(), &[chord(maj7_spec(), note(1, 0))]);
    }

    #[test]
    fn eta_expansion_aliases_a_function() {
        // `let g a = f a` is the alias form (`let g = f` errors below).
        let mul = parse_with_prelude("let f a = M a\nlet g a = f a\ng 2").unwrap();
        assert_eq!(mul.exprs(), &[chord(major_spec(), note(2, 0))]);
    }

    #[test]
    fn let_higher_order_alias_errors() {
        // No higher-order functions: `f` wants an argument, so `let g = f`
        // fails to parse. Alias via eta-expansion instead.
        assert!(parse_with_prelude("let f a = M a\nlet g = f\n").is_err());
    }

    #[test]
    fn let_params_shadow_outer_lets() {
        // `let x = { 1 }; let f x = { x 2 }; f { 3 }`: the parameter shadows
        // the outer `x` (no capture); the argument `{ 3 }` substitutes
        // structurally, so the body is `{ { 3 } 2 }`.
        let mul = parse("let x = { 1 }\nlet f x = { x 2 }\nf { 3 }").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Sequence(vec![
                Expr::Sequence(vec![note(3, 0)]),
                note(2, 0),
            ])]
        );
    }

    #[test]
    fn let_inner_application_resolves_eagerly() {
        // `let g a = { f a }` with `f` arity 1 stores `f`'s body with
        // `Ref(a)` spliced in; `g { 3 }` substitutes `{ 3 }` through it.
        let mul = parse_with_prelude("let f b = dorian b\nlet g a = { f a }\ng { 3 }").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Sequence(vec![Expr::Context(Context {
                pushes: vec![Push::Scale(Scale::from_spec("0_2_3_5_7_9_10").unwrap())],
                inner: Box::new(Expr::Sequence(vec![note(3, 0)])),
            })])]
        );
    }

    #[test]
    fn let_parameters_are_leaves_not_heads() {
        // Grammar 1.1: a `let` body is one expression, so `let f a = a 1`
        // has body `Ref(a)` and `1` is a separate top-level expression —
        // `a` does not apply to `1`.
        let mul = parse("let f a = a 1").unwrap();
        assert_eq!(mul.exprs(), &[note(1, 0)]);
        // Applying `f` substitutes its parameter: `f 2` plays `2`.
        let mul = parse("let f a = a 1\nf 2").unwrap();
        assert_eq!(mul.exprs(), &[note(1, 0), note(2, 0)]);
    }

    #[test]
    fn rejects_malformed_let_items() {
        assert!(parse("let x").is_err()); // no `=`
        assert!(parse("let x y").is_err()); // no `=`
        assert!(parse("let let = 1").is_err()); // `let` is reserved
        assert!(parse("let = 1").is_err()); // `=` is not a name
        assert!(parse("let 3 = 1").is_err()); // names start with a letter or `_`
        assert!(parse("let x = 1\nlet x = 2").is_err()); // duplicate
    }

    #[test]
    fn rejects_let_inside_blocks() {
        // Top-level `let` only (v1).
        assert!(parse("{ let x = 1 }").is_err());
        assert!(parse("[ let x = 1 ]").is_err());
    }

    #[test]
    fn rejects_arity_mismatch() {
        // `f` arity 2 called with one argument.
        assert!(parse("let f a b = { a b }\nf 1").is_err());
    }

    #[test]
    fn rejects_recursive_let() {
        // Define-before-use: an unclassifiable name inside its own body is
        // an unknown word. (`xy` is not a pitch letter, ... ; chord/scale
        // vocabulary lives in the prelude, which `parse` does not load.)
        assert!(parse("let xy a = { xy a }").is_err());
        // Note: single letters that are pitch names (`f`, `g`, `c`, ...)
        // classify as built-ins instead, so they do not error as recursion —
        // `let f a = { f a }` parses with `f` as the pitch F (tonic 5) inside
        // the body.
        let mul = parse("let f a = { f a }").unwrap();
        assert!(mul.exprs().is_empty());
        let err = parse("let xy a = { xy a }").unwrap_err();
        assert!(err.contains("unknown word `xy`"), "{err}");
    }

    #[test]
    fn let_errors_carry_messages_and_positions() {
        let err = parse("1\nlet x").unwrap_err();
        assert!(err.contains("line 2"), "{err}");
        assert!(err.contains("`let` expects `=`"), "{err}");

        let err = parse("let let = 1").unwrap_err();
        assert!(err.contains("invalid name `let`"), "{err}");

        let err = parse("let x = 1\nlet x = 2").unwrap_err();
        assert!(err.contains("already defined"), "{err}");

        let err = parse("let f a b = { a b }\nf 1").unwrap_err();
        assert!(err.contains("line 2"), "{err}");
        assert!(err.contains("`f` expects 2 arguments"), "{err}");

        let err = parse("{ let x = 1 }").unwrap_err();
        assert!(err.contains("top level"), "{err}");

        let err = parse("xyz").unwrap_err();
        assert!(err.contains("unknown word `xyz`"), "{err}");
    }

    #[test]
    fn parse_with_prelude_seeds_the_scope_but_stays_additive() {
        // User definitions that don't collide with the prelude work as usual.
        let text = "let q = { 1 3 5 }\nq";
        assert_eq!(
            parse_with_prelude(text).unwrap().exprs(),
            parse(text).unwrap().exprs()
        );
        // User duplicates still error against the shared scope.
        assert!(parse_with_prelude("let x = 1\nlet x = 2").is_err());
    }

    // -- Multi-file processing (roadmap.md) ----------------------------------

    #[test]
    fn multi_source_parses_sources_in_order_with_a_shared_scope() {
        // `let` definitions from earlier sources are visible to later ones;
        // the combined AST is the concatenation of the sources' expressions.
        let mul = parse_with_prelude_multi(&[
            ("a.mul", "let riff a = M7 a\nlet c = { 1 3 5 }"),
            ("b.mul", "riff 1\nc\n"),
        ])
        .unwrap();
        assert_eq!(
            mul.exprs(),
            &[
                chord(maj7_spec(), note(1, 0)),
                Expr::Sequence(vec![note(1, 0), note(3, 0), note(5, 0)]),
            ]
        );
        // A single source behaves exactly like `parse_with_prelude`.
        assert_eq!(
            parse_with_prelude_multi(&[("", "let q = { 1 3 5 }\nq")])
                .unwrap()
                .exprs(),
            parse_with_prelude("let q = { 1 3 5 }\nq").unwrap().exprs()
        );
    }

    #[test]
    fn multi_source_rejects_references_to_later_definitions() {
        // Processing is in order: a name defined in a later source is an
        // unknown word in an earlier one.
        let err = parse_with_prelude_multi(&[("a.mul", "xyzzy 1"), ("b.mul", "let xyzzy a = M a")])
            .unwrap_err();
        assert!(err.contains("unknown word `xyzzy`"), "{err}");
        // ... and the error names the offending source.
        assert!(err.starts_with("a.mul: "), "{err}");
    }

    #[test]
    fn multi_source_rejects_duplicates_across_sources() {
        // Redefining an earlier source's name (or a prelude name) is an
        // error, reported against the later source.
        let err = parse_with_prelude_multi(&[("a.mul", "let q = 1"), ("b.mul", "let q = 2")])
            .unwrap_err();
        assert!(err.contains("already defined"), "{err}");
        assert!(err.starts_with("b.mul: "), "{err}");
        let err = parse_with_prelude_multi(&[("a.mul", "1"), ("b.mul", "let m7 = 1")]).unwrap_err();
        assert!(err.contains("already defined"), "{err}");
    }

    #[test]
    fn multi_source_single_source_errors_are_unprefixed() {
        // One source keeps the bare parse error (no name prefix).
        let err = parse_with_prelude_multi(&[("a.mul", "xyzzy")]).unwrap_err();
        assert!(!err.contains("a.mul"), "{err}");
        assert!(err.contains("unknown word `xyzzy`"), "{err}");
    }

    // -- Prelude (Step 3 of functions-plan.md) ---------------------------------

    #[test]
    fn prelude_is_valid_mul() {
        // Loading the prelude parses cleanly: an empty user file succeeds.
        assert!(parse_with_prelude("").unwrap().exprs().is_empty());
        assert!(parse_with_prelude("  \n").unwrap().exprs().is_empty());
    }

    #[test]
    fn prelude_defines_the_full_chord_and_scale_vocabulary() {
        // Every row of chords_and_scales.md is a prelude binding (54 chords
        // + 31 scales), each a one-argument function taking `a`, plus the 14
        // degree constants (`I`–`VII`, `i`–`vii`).
        let mut scope = Scope::default();
        parse_inner(PRELUDE, &mut scope).expect("prelude must parse");
        let chords = [
            "M",
            "m",
            "aug",
            "dim",
            "P5",
            "M6",
            "m6",
            "M6/9",
            "m6/9",
            "Dom7",
            "M7",
            "m7",
            "mMaj7",
            "dim7",
            "m7b5",
            "aug7",
            "Dom7#11",
            "Dom7b5",
            "M7#5",
            "M7b5",
            "m7#5",
            "M7#11",
            "dimMaj7",
            "add9",
            "M9",
            "m9",
            "M11",
            "m11",
            "M13",
            "m13",
            "Dom9",
            "Dom11",
            "Dom13",
            "M9#11",
            "Dom9#11",
            "Dom7b9",
            "Dom7#9",
            "Dom7b13",
            "Dom7#5",
            "Dom9b5",
            "Dom9#5",
            "Dom7b9#11",
            "Dom7#9#11",
            "Dom7b5#9",
            "m11b5",
            "m13b5",
            "sus2",
            "sus4",
            "Dom7sus4",
            "Dom9sus4",
            "Dom13sus4",
            "add4",
            "madd9",
            "madd11",
        ];
        let scales = [
            "major",
            "chromatic",
            "harmonic-major",
            "ionian",
            "dorian",
            "phrygian",
            "lydian",
            "mixolydian",
            "aeolian",
            "locrian",
            "minor",
            "harmonic-minor",
            "melodic-minor",
            "major-pentatonic",
            "minor-pentatonic",
            "major-blues",
            "minor-blues",
            "major-b6-pentatonic",
            "minor-6-pentatonic",
            "altered",
            "phrygian-dominant",
            "locrian-#2",
            "lydian-dominant",
            "whole-tone",
            "whole-half-diminished",
            "half-whole-diminished",
            "major-bebop",
            "dominant-bebop",
            "minor-bebop",
            "double-harmonic",
            "hungarian-minor",
        ];
        let degrees = [
            "I", "II", "III", "IV", "V", "VI", "VII", "i", "ii", "iii", "iv", "v", "vi", "vii",
        ];
        assert_eq!(
            scope.bindings.len(),
            chords.len() + scales.len() + degrees.len(),
            "prelude should define exactly the table vocabulary plus degrees"
        );
        // Chords and scales: one-argument functions (`a` supplies the root);
        // chord bodies are chord expressions, scale bodies scale contexts.
        for name in chords.iter().chain(&scales) {
            let binding = scope
                .lookup(name)
                .unwrap_or_else(|| panic!("prelude is missing `{name}`"));
            assert_eq!(
                binding
                    .params
                    .iter()
                    .map(|p| p.name.as_str())
                    .collect::<Vec<_>>(),
                ["a"],
                "`{name}` should take one parameter"
            );
            let is_chord = matches!(binding.body, Expr::Chord(_));
            let is_scale = matches!(binding.body, Expr::Context(_));
            assert!(
                is_chord != is_scale,
                "`{name}` body should be a chord or a scale context"
            );
            assert_eq!(is_chord, chords.contains(name), "`{name}` kind");
        }
        // Degrees: constants (no parameters) wrapping a chord.
        for name in &degrees {
            let binding = scope
                .lookup(name)
                .unwrap_or_else(|| panic!("prelude is missing `{name}`"));
            assert!(binding.params.is_empty(), "`{name}` should be a constant");
            assert!(
                matches!(binding.body, Expr::Chord(_)),
                "`{name}` should wrap a chord"
            );
        }
    }

    #[test]
    fn every_prelude_name_resolves_at_expression_position() {
        // Smoke test: each binding resolves at expression position (exercises
        // the awkward word forms — `M6/9`, `Dom7#9`, `locrian-#2`, … —
        // through the real resolver). Functions take the trailing `1` as
        // their argument; degree constants don't consume, so `1` is an
        // ordinary sibling — both must parse.
        let mut scope = Scope::default();
        parse_inner(PRELUDE, &mut scope).expect("prelude must parse");
        for binding in &scope.bindings {
            let text = format!("{} 1", binding.name);
            parse_with_prelude(&text).unwrap_or_else(|e| panic!("`{}` failed: {e}", binding.name));
        }
    }

    #[test]
    fn prelude_names_apply_like_the_direct_heads() {
        // `m7 { 1 3 5 }` is the prelude binding applied to a sequence of
        // roots: identical AST to the direct `Chord` form.
        assert_eq!(
            parse_with_prelude("m7 { 1 3 5 }").unwrap().exprs(),
            parse("Chord 0_3_7_10 { 1 3 5 }").unwrap().exprs()
        );
        // Scales desugar to scale contexts, like the `Scale` head.
        assert_eq!(
            parse_with_prelude("harmonic-minor { 1 2 3 }")
                .unwrap()
                .exprs(),
            parse("Scale 0_2_3_5_7_8_11 { 1 2 3 }").unwrap().exprs()
        );
        // Degree constants are the chord definitions applied to their degree:
        // `I` ≡ `Chord 0_4_7 1`, `ii` ≡ `Chord 0_3_7 2`.
        assert_eq!(
            parse_with_prelude("I").unwrap().exprs(),
            parse("Chord 0_4_7 1").unwrap().exprs()
        );
        assert_eq!(
            parse_with_prelude("ii").unwrap().exprs(),
            parse("Chord 0_3_7 2").unwrap().exprs()
        );
    }

    #[test]
    fn prelude_degree_constants_do_not_eat_following_expressions() {
        // `I` is a constant (arity 0): it clones its body in place and never
        // consumes a following expression — `3` is an ordinary sibling.
        let mul = parse_with_prelude("I 3").unwrap();
        assert_eq!(mul.exprs(), &[chord(major_spec(), note(1, 0)), note(3, 0)]);
        // Degrees compose in sequences, as in `{ I ii iii }`.
        let mul = parse_with_prelude("{ I ii }").unwrap();
        assert_eq!(mul.exprs(), &[Expr::Sequence(vec![major(1), minor(2)])]);
    }

    #[test]
    fn vocabulary_is_prelude_only() {
        // The base language has no scale or chord tables: vocabulary words
        // resolve through the prelude scope, and are unknown words without
        // it. Pitch names remain built-in.
        assert!(parse("dorian 1").is_err());
        assert!(parse("M7 1").is_err());
        assert!(parse("I").is_err());
        assert!(parse_with_prelude("dorian 1").is_ok());
        assert!(parse_with_prelude("M7 1").is_ok());
        assert!(parse_with_prelude("I").is_ok());
        assert!(parse("F5 1").is_ok());
        // `dorian` desugars to the same AST as its `Scale` definition.
        assert_eq!(
            parse_with_prelude("dorian { 1 3 5 }").unwrap().exprs(),
            parse("Scale 0_2_3_5_7_9_10 { 1 3 5 }").unwrap().exprs()
        );
    }

    #[test]
    fn prelude_names_are_reserved() {
        // Redefining a prelude name is an error (functions-plan.md decision 6).
        let err = parse_with_prelude("let m7 = 1").unwrap_err();
        assert!(err.contains("already defined"), "{err}");
        let err = parse_with_prelude("let dorian a = Scale 0_2_4_5_7_9_11 a").unwrap_err();
        assert!(err.contains("already defined"), "{err}");
        // `parse` stays prelude-free: prelude-only names are unknown words.
        assert!(parse("m7 1").is_err());
    }

    #[test]
    fn prelude_heads_need_an_argument() {
        // A bare prelude name is a function call missing its argument.
        let err = parse_with_prelude("m7").unwrap_err();
        assert!(err.contains("`m7` expects 1 argument"), "{err}");
        let err = parse_with_prelude("dorian").unwrap_err();
        assert!(err.contains("`dorian` expects 1 argument"), "{err}");
    }

    #[test]
    fn prelude_special_character_names_work() {
        // `-`, `#`, and `/` are word characters (pause is the exact word
        // `-`), so names like `M6/9`, `Dom7#9`, and `locrian-#2` work.
        assert!(parse_with_prelude("M6/9 1").is_ok());
        assert!(parse_with_prelude("Dom7#9 1").is_ok());
        let mul = parse_with_prelude("locrian-#2 1").unwrap();
        assert!(matches!(mul.exprs()[0], Expr::Context(_)));
        // Pause is unaffected by the prelude.
        assert_eq!(
            parse_with_prelude("-").unwrap().exprs(),
            parse("-").unwrap().exprs()
        );
    }

    // -- `Scale` / `Chord` heads (Step 2 of functions-plan.md) ----------------

    #[test]
    fn parses_a_scale_head_as_a_scale_context() {
        // `Scale` desugars at parse time to the same AST as the prelude's
        // named scale: the spec is a `_`-joined list of semitone offsets
        // (chord-like notation, roadmap.md).
        let spec = parse("Scale 0_2_3_5_7_9_10 { 1 3 5 }").unwrap();
        let named = parse_with_prelude("dorian { 1 3 5 }").unwrap();
        assert_eq!(spec.exprs(), named.exprs());
    }

    #[test]
    fn parses_a_chord_spec_head() {
        // `Chord 0_3_7 1`: the spec is a `_`-joined list of root-relative
        // semitone offsets (here a minor triad).
        let mul = parse("Chord 0_3_7 1").unwrap();
        assert_eq!(mul.exprs(), &[chord(vec![0, 3, 7], note(1, 0))]);
    }

    #[test]
    fn parses_negative_chord_specs() {
        // Chord spec tones may be negative, sitting below the root (the raw
        // material for inversions below it, roadmap.md).
        let mul = parse("Chord 0_-5 1").unwrap();
        assert_eq!(mul.exprs(), &[chord(vec![0, -5], note(1, 0))]);
    }

    #[test]
    fn scale_and_chord_heads_are_case_sensitive() {
        // Lowercase words are not the built-in heads.
        assert!(parse("scale 0_2_4_5_7_9_11 1").is_err());
        assert!(parse("chord 1_3 1").is_err());
    }

    #[test]
    fn rejects_bad_scale_and_chord_specs() {
        assert!(parse("Scale xyz 1").is_err()); // bad spec
        assert!(parse("Scale 0_2_b 1").is_err()); // bad tone
        assert!(parse("Scale { 1 }").is_err()); // the spec is a raw word
        assert!(parse("Scale").is_err()); // missing spec
        assert!(parse("Scale 0_2_4_7_9").is_err()); // missing expression
        assert!(parse("Scale 0_32768 1").is_err()); // i16 range
        assert!(parse("Chord 1_b 1").is_err()); // bad tone list
        assert!(parse("Chord 1_3").is_err()); // missing expression
    }

    #[test]
    fn scale_and_chord_errors_point_at_the_spec() {
        let err = parse("Scale xyz 1").unwrap_err();
        assert!(err.contains("invalid scale spec `xyz`"), "{err}");
        let err = parse("Chord 1_b 1").unwrap_err();
        assert!(err.contains("invalid chord spec `1_b`"), "{err}");
    }

    #[test]
    fn let_bodies_can_use_chord_and_scale_heads() {
        // `let m7 a = Chord 0_3_7_10 a` + `m7 1` (the prelude's own shape).
        let mul = parse("let m7 a = Chord 0_3_7_10 a\nm7 1").unwrap();
        assert_eq!(mul.exprs(), &[chord(vec![0, 3, 7, 10], note(1, 0))]);
    }

    // -- Repetition (`Nx a`, roadmap.md) --------------------------------------

    #[test]
    fn parses_a_repetition_as_a_sequence_of_copies() {
        // `3x { 1 2 }` desugars to `{ { 1 2 } { 1 2 } { 1 2 } }`.
        let once = Expr::Sequence(vec![note(1, 0), note(2, 0)]);
        let mul = parse("3x { 1 2 }").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Sequence(vec![
                once.clone(),
                once.clone(),
                once.clone()
            ])]
        );
    }

    #[test]
    fn parses_multi_digit_and_single_repetitions() {
        // N can be more than one digit.
        assert_eq!(
            parse("12x 1").unwrap().exprs(),
            &[Expr::Sequence(vec![note(1, 0); 12])]
        );
        // `1x` wraps one copy; `0x` wraps nothing (an empty sequence).
        assert_eq!(
            parse("1x 1").unwrap().exprs(),
            &[Expr::Sequence(vec![note(1, 0)])]
        );
        assert_eq!(parse("0x 1").unwrap().exprs(), &[Expr::Sequence(vec![])]);
    }

    #[test]
    fn repetition_wraps_one_expression_like_any_head() {
        // The wrapped expression is parsed like any head's argument: a head
        // nests inside a repetition...
        let mul = parse("2x len 1/4 1").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Sequence(vec![
                Expr::Context(Context {
                    pushes: vec![Push::Duration(Duration::new(1, 4))],
                    inner: Box::new(note(1, 0)),
                }),
                Expr::Context(Context {
                    pushes: vec![Push::Duration(Duration::new(1, 4))],
                    inner: Box::new(note(1, 0)),
                }),
            ])]
        );
        // ...and a repetition inside a head.
        let mul = parse("len 1/4 2x 1").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Context(Context {
                pushes: vec![Push::Duration(Duration::new(1, 4))],
                inner: Box::new(Expr::Sequence(vec![note(1, 0), note(1, 0)])),
            })]
        );
    }

    #[test]
    fn repetition_desugars_inside_let_bodies() {
        // `let f a = 3x a` desugars its body at parse time; applying `f`
        // substitutes the argument into every copy, matching the direct form.
        assert_eq!(
            parse("let f a = 3x a\nf { 1 2 }").unwrap().exprs(),
            parse("3x { 1 2 }").unwrap().exprs()
        );
    }

    #[test]
    fn rejects_malformed_repetition() {
        // The count is required and lowercase; a bare `x` is no word at all.
        let err = parse("3x").unwrap_err();
        assert!(err.contains("`3x` expects an expression"), "{err}");
        assert!(parse("x 1").is_err());
        assert!(parse("3xx 1").is_err()); // only one `x`
        assert!(parse("3X 1").is_err()); // lowercase `x` only
        assert!(parse("3x4 1").is_err()); // digits only before the `x`
    }

    // -- Chord inversions (`inv N a`, roadmap.md) -----------------------------

    #[test]
    fn parses_an_inv_head_as_an_inversion_context() {
        // `inv 1 1` is a context pushing Inversion 1 around the note.
        let mul = parse("inv 1 1").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Context(Context {
                pushes: vec![Push::Inversion(Slot::Value(1))],
                inner: Box::new(note(1, 0)),
            })]
        );
    }

    #[test]
    fn parses_negative_and_zero_inv_counts() {
        // Negative counts (moving the highest tone down) and 0 (the
        // identity) are valid; the count is a raw signed word, not a note.
        let mul = parse("inv -2 1_3_5").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Context(Context {
                pushes: vec![Push::Inversion(Slot::Value(-2))],
                inner: Box::new(Expr::Literal(Literal::Notes(
                    vec![n(1, 0), n(3, 0), n(5, 0)],
                    None
                ))),
            })]
        );
        let mul = parse("inv 0 1").unwrap();
        assert!(matches!(mul.exprs()[0], Expr::Context(_)));
        // The count itself can be multi-digit.
        let mul = parse("inv 12 1").unwrap();
        match &mul.exprs()[0] {
            Expr::Context(c) => assert_eq!(c.pushes, vec![Push::Inversion(Slot::Value(12))]),
            other => panic!("expected a context, got {other:?}"),
        }
    }

    #[test]
    fn inv_wraps_one_expression_like_any_head() {
        // `inv` eats exactly one following expression; a head nests inside
        // it, and an inversion inside a head compiles inside it.
        let mul = parse("len 1/4 inv 2 1").unwrap();
        match &mul.exprs()[0] {
            Expr::Context(c) => {
                assert_eq!(c.pushes, vec![Push::Duration(Duration::new(1, 4))]);
                match &*c.inner {
                    Expr::Context(inner) => {
                        assert_eq!(inner.pushes, vec![Push::Inversion(Slot::Value(2))]);
                        assert_eq!(*inner.inner, note(1, 0));
                    }
                    other => panic!("expected an inversion context, got {other:?}"),
                }
            }
            other => panic!("expected a context, got {other:?}"),
        }
        // And a repetition inside an inversion wraps the whole inversion.
        let mul = parse("2x inv 1 3").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Sequence(vec![
                Expr::Context(Context {
                    pushes: vec![Push::Inversion(Slot::Value(1))],
                    inner: Box::new(note(3, 0)),
                }),
                Expr::Context(Context {
                    pushes: vec![Push::Inversion(Slot::Value(1))],
                    inner: Box::new(note(3, 0)),
                }),
            ])]
        );
    }

    #[test]
    fn inv_composes_with_the_prelude_chord_heads() {
        // The roadmap's `M inv 1 1`: the prelude's `M` wraps the inversion,
        // which wraps the note.
        let mul = parse_with_prelude("M inv 1 1").unwrap();
        match &mul.exprs()[0] {
            Expr::Chord(c) => {
                assert_eq!(c.spec, vec![0, 4, 7]);
                match &*c.inner {
                    Expr::Context(inner) => {
                        assert_eq!(inner.pushes, vec![Push::Inversion(Slot::Value(1))]);
                        assert_eq!(*inner.inner, note(1, 0));
                    }
                    other => panic!("expected an inversion context, got {other:?}"),
                }
            }
            other => panic!("expected a chord, got {other:?}"),
        }
    }

    #[test]
    fn rejects_malformed_inv() {
        // The count is required and must be a whole number ...
        let err = parse("inv").unwrap_err();
        assert!(err.contains("`inv` expects a whole number"), "{err}");
        let err = parse("inv 1").unwrap_err();
        assert!(err.contains("`inv` expects an expression"), "{err}");
        let err = parse("inv abc 1").unwrap_err();
        assert!(err.contains("expects a whole number"), "{err}");
        assert!(parse("inv 3x 1").is_err()); // a repetition word is no count
        assert!(parse("inv 1/4 1").is_err()); // ... nor a note word
        assert!(parse("inv 32768 1").is_err()); // i16 range
        // The keyword is case-sensitive, like `Scale`/`Chord`.
        assert!(parse("INV 1 1").is_err());
        assert!(parse("Inv 1 1").is_err());
        // `i` and `ii` are prelude degrees, not the inversion keyword.
        assert!(parse("i 1").is_err()); // unknown without the prelude
        assert!(parse_with_prelude("i 1").is_ok());
    }

    #[test]
    fn inv_is_shadowable_by_a_let() {
        // Scope resolution runs before built-ins: a user `let inv` shadows
        // the keyword (the same way any built-in word can be shadowed).
        let mul = parse("let inv a = { a 2 }\ninv 1").unwrap();
        assert_eq!(mul.exprs(), &[Expr::Sequence(vec![note(1, 0), note(2, 0)])]);
    }

    // -- Chord scales (`arp N a`, roadmap.md) -----------------------------------

    #[test]
    fn parses_an_arp_head() {
        // `arp 1 1`: a chord-scale head over degree 1 and one note.
        let mul = parse("arp 1 1").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Arp(Arp {
                degree: Slot::Value(1),
                inner: Box::new(note(1, 0)),
            })]
        );
        // Negative degrees count down from the tonic, like notes.
        let mul = parse("arp -1 1").unwrap();
        match &mul.exprs()[0] {
            Expr::Arp(a) => {
                assert_eq!(a.degree, Slot::Value(-1));
                assert_eq!(*a.inner, note(1, 0));
            }
            other => panic!("expected an arp, got {other:?}"),
        }
        // The degree itself can be multi-digit.
        let mul = parse("arp 12 1").unwrap();
        match &mul.exprs()[0] {
            Expr::Arp(a) => assert_eq!(a.degree, Slot::Value(12)),
            other => panic!("expected an arp, got {other:?}"),
        }
    }

    #[test]
    fn arp_wraps_one_expression_like_any_head() {
        // `arp` eats exactly one following expression; a head nests inside
        // it, and an arp inside a head compiles inside it.
        let mul = parse_with_prelude("arp 1 M 2").unwrap();
        match &mul.exprs()[0] {
            Expr::Arp(a) => {
                assert_eq!(a.degree, Slot::Value(1));
                match &*a.inner {
                    Expr::Chord(c) => {
                        assert_eq!(c.spec, vec![0, 4, 7]);
                        assert_eq!(*c.inner, note(2, 0));
                    }
                    other => panic!("expected a chord, got {other:?}"),
                }
            }
            other => panic!("expected an arp, got {other:?}"),
        }
        // And an arp inside a chord head wraps the note.
        let mul = parse_with_prelude("M9 arp 1 1").unwrap();
        match &mul.exprs()[0] {
            Expr::Chord(c) => {
                assert_eq!(c.spec, vec![0, 4, 7, 11, 14]);
                assert!(matches!(*c.inner, Expr::Arp(_)));
            }
            other => panic!("expected a chord, got {other:?}"),
        }
    }

    #[test]
    fn rejects_malformed_arp() {
        // The degree is required and must be a whole number ...
        let err = parse("arp").unwrap_err();
        assert!(err.contains("`arp` expects a degree"), "{err}");
        let err = parse("arp 1").unwrap_err();
        assert!(err.contains("`arp` expects an expression"), "{err}");
        let err = parse("arp abc 1").unwrap_err();
        assert!(err.contains("expects a degree"), "{err}");
        assert!(parse("arp 3x 1").is_err()); // a repetition word is no degree
        assert!(parse("arp 1/4 1").is_err()); // ... nor a note word
        assert!(parse("arp 3b 1").is_err()); // no accidentals on the degree
        assert!(parse("arp 32768 1").is_err()); // i16 range
        // ... and the zeroth degree does not exist in MUL, like the zeroth
        // note.
        let err = parse("arp 0 1").unwrap_err();
        assert!(err.contains("does not exist"), "{err}");
        let err = parse("arp -0 1").unwrap_err();
        assert!(err.contains("does not exist"), "{err}");
        // The keyword is case-sensitive, like `Scale`/`Chord`/`inv`.
        assert!(parse("ARP 1 1").is_err());
        assert!(parse("Arp 1 1").is_err());
    }

    #[test]
    fn arp_is_shadowable_by_a_let() {
        // Scope resolution runs before built-ins: a user `let arp` shadows
        // the keyword (the same way any built-in word can be shadowed).
        let mul = parse("let arp a = { a 2 }\narp 1").unwrap();
        assert_eq!(mul.exprs(), &[Expr::Sequence(vec![note(1, 0), note(2, 0)])]);
    }

    #[test]
    fn arp_desugars_inside_let_bodies() {
        // An arp stored in a function body substitutes like any other head.
        assert_eq!(
            parse("let f a = arp 1 a\nf 3").unwrap().exprs(),
            parse("arp 1 3").unwrap().exprs()
        );
    }

    // -- Value parameters (plans/value-params-plan.md) -------------------------

    #[test]
    fn value_parameters_forward_into_arp_degrees() {
        // The motivating case: `let f c1 c2 a = { arp c1 a arp c2 a }` +
        // `f 1 -1 { 1 3 5 }` is the hand-written
        // `{ arp 1 { 1 3 5 } arp -1 { 1 3 5 } }`.
        assert_eq!(
            parse("let f c1 c2 a = { arp c1 a arp c2 a }\nf 1 -1 { 1 3 5 }")
                .unwrap()
                .exprs(),
            parse("{ arp 1 { 1 3 5 } arp -1 { 1 3 5 } }")
                .unwrap()
                .exprs()
        );
        // A value parameter may feed the same slot twice.
        assert_eq!(
            parse("let f c a = { arp c a arp c a }\nf 2 1")
                .unwrap()
                .exprs(),
            parse("{ arp 2 1 arp 2 1 }").unwrap().exprs()
        );
        // ... and a function may mix value and expression parameters.
        assert_eq!(
            parse("let f c a = arp c a\nlet g c x = f c x\ng 2 1")
                .unwrap()
                .exprs(),
            parse("arp 2 1").unwrap().exprs()
        );
        // Unused parameters default to expression kind.
        assert_eq!(
            parse("let f c a = { a }\nf 1 2").unwrap().exprs(),
            parse("{ 2 }").unwrap().exprs()
        );
    }

    #[test]
    fn value_parameters_forward_into_inv_vel_and_tempo() {
        // The same deferral works for every phase-1 integer slot.
        assert_eq!(
            parse("let f n a = inv n a\nf 2 1_3_5").unwrap().exprs(),
            parse("inv 2 1_3_5").unwrap().exprs()
        );
        assert_eq!(
            parse("let v n a = vel n a\nv 100 1").unwrap().exprs(),
            parse("vel 100 1").unwrap().exprs()
        );
        assert_eq!(
            parse("let t n a = tempo n a\nt 60 1").unwrap().exprs(),
            parse("tempo 60 1").unwrap().exprs()
        );
    }

    #[test]
    fn value_parameters_forward_through_chains() {
        // `g` forwards its parameter into `f`'s value slot: `g`'s stored
        // body defers as a `Slot::Ref` to `g`'s own parameter, resolved
        // when `g` is applied.
        let text = "let f c a = arp c a\nlet g c a = f c a\ng 2 { 1 3 }";
        assert_eq!(
            parse(text).unwrap().exprs(),
            parse("arp 2 { 1 3 }").unwrap().exprs()
        );
        // Three levels: the forward hops one binding per application.
        let text = "let f c a = arp c a\nlet g c a = f c a\nlet h c a = g c a\nh 2 1";
        assert_eq!(
            parse(text).unwrap().exprs(),
            parse("arp 2 1").unwrap().exprs()
        );
        // A value parameter may also feed a nested function's slot directly.
        assert_eq!(
            parse("let f c a = arp c a\nlet g c = f c 1\ng 2")
                .unwrap()
                .exprs(),
            parse("arp 2 1").unwrap().exprs()
        );
    }

    #[test]
    fn value_parameter_constants_work() {
        // A constant body may hold a value slot with a literal token; using
        // the constant clones it like any other body.
        assert_eq!(
            parse("let h = arp 3 1\nh").unwrap().exprs(),
            parse("arp 3 1").unwrap().exprs()
        );
    }

    #[test]
    fn rejects_bad_value_arguments() {
        // The token is validated against the head slots the parameter feeds,
        // with the head's own error message at the call site.
        let err = parse("let f c a = arp c a\nf x 1").unwrap_err();
        assert!(err.contains("`arp` expects a degree (got `x`)"), "{err}");
        let err = parse("let f c a = arp c a\nf 0 1").unwrap_err();
        assert!(err.contains("does not exist"), "{err}");
        let err = parse("let f n a = inv n a\nf abc 1").unwrap_err();
        assert!(err.contains("expects a whole number"), "{err}");
        let err = parse("let v n a = vel n a\nv 200 1").unwrap_err();
        assert!(err.contains("expects a velocity 0-127"), "{err}");
        let err = parse("let t n a = tempo n a\nt abc 1").unwrap_err();
        assert!(err.contains("`tempo` expects a number"), "{err}");
        // A missing or malformed value argument names the parameter.
        let err = parse("let f c a = arp c a\nf").unwrap_err();
        assert!(err.contains("`f`'s parameter `c` expects a value"), "{err}");
        let err = parse("let f c a = arp c a\nf { 1 } 2").unwrap_err();
        assert!(err.contains("`f`'s parameter `c` expects a value"), "{err}");
    }

    #[test]
    fn rejects_mixed_use_parameters() {
        // A parameter used as both a value and an expression is an error at
        // definition time (plans/value-params-plan.md decision 1).
        let err = parse("let f c a = { arp c a c }").unwrap_err();
        assert!(
            err.contains("used as both a value and an expression"),
            "{err}"
        );
    }

    #[test]
    fn value_parameters_may_feed_several_slots() {
        // A parameter used in two different value slots is fine: the token
        // is validated against every slot it feeds (here `arp` and `inv`).
        assert_eq!(
            parse("let f c a = { arp c a inv c 1 }\nf 2 3")
                .unwrap()
                .exprs(),
            parse("{ arp 2 3 inv 2 1 }").unwrap().exprs()
        );
        // ... but a token invalid for one of them errors at the call site
        // (200 is a degree and an inversion count, but no velocity).
        let err = parse("let f c a = { arp c a vel c 1 }\nf 200 3").unwrap_err();
        assert!(
            err.contains("`vel` expects a velocity 0-127 (got `200`)"),
            "{err}"
        );
    }

    // -- Transposition (`<N a`, roadmap.md) ------------------------------------

    #[test]
    fn parses_transposition_heads() {
        // `<N a`: down N semitones; `>N a`: up N semitones.
        let mul = parse("<3 1").unwrap();
        assert_eq!(
            mul.exprs(),
            &[Expr::Transpose(Transpose {
                semitones: -3,
                inner: Box::new(note(1, 0)),
            })]
        );
        let mul = parse(">3 1").unwrap();
        match &mul.exprs()[0] {
            Expr::Transpose(t) => {
                assert_eq!(t.semitones, 3);
                assert_eq!(*t.inner, note(1, 0));
            }
            other => panic!("expected a transposition, got {other:?}"),
        }
        // `<<N`/`>>N` are octaves: 12 semitones each.
        assert_eq!(parse_transpose_count("<<2"), Some(-24));
        assert_eq!(parse_transpose_count(">>2"), Some(24));
        let mul = parse("<<2 1").unwrap();
        match &mul.exprs()[0] {
            Expr::Transpose(t) => assert_eq!(t.semitones, -24),
            other => panic!("expected a transposition, got {other:?}"),
        }
        // Multi-digit counts, the identity (`<0`), and the bounds.
        let mul = parse("<12 1").unwrap();
        match &mul.exprs()[0] {
            Expr::Transpose(t) => assert_eq!(t.semitones, -12),
            other => panic!("expected a transposition, got {other:?}"),
        }
        let mul = parse("<0 1").unwrap();
        match &mul.exprs()[0] {
            Expr::Transpose(t) => assert_eq!(t.semitones, 0),
            other => panic!("expected a transposition, got {other:?}"),
        }
        // The signed result must fit the MIL TRPO count (i16).
        assert_eq!(parse_transpose_count("<32767"), Some(-32767));
        assert_eq!(parse_transpose_count(">32767"), Some(32767));
        assert_eq!(parse_transpose_count("<<2730"), Some(-32760));
        assert_eq!(parse_transpose_count(">>2730"), Some(32760));
        assert_eq!(parse_transpose_count("<<2731"), None);
        assert_eq!(parse_transpose_count("<32768"), None);
    }

    #[test]
    fn transpose_wraps_one_expression_like_any_head() {
        // A transposition eats exactly one following expression: it nests
        // inside a head, and a head nests inside it.
        let mul = parse("<2 Chord 0_4_7 1").unwrap();
        match &mul.exprs()[0] {
            Expr::Transpose(t) => {
                assert_eq!(t.semitones, -2);
                match &*t.inner {
                    Expr::Chord(c) => {
                        assert_eq!(c.spec, vec![0, 4, 7]);
                        assert_eq!(*c.inner, note(1, 0));
                    }
                    other => panic!("expected a chord, got {other:?}"),
                }
            }
            other => panic!("expected a transposition, got {other:?}"),
        }
        let mul = parse("Chord 0_4_7 >1 1").unwrap();
        match &mul.exprs()[0] {
            Expr::Chord(c) => {
                assert_eq!(c.spec, vec![0, 4, 7]);
                assert!(matches!(*c.inner, Expr::Transpose(_)));
            }
            other => panic!("expected a chord, got {other:?}"),
        }
    }

    #[test]
    fn rejects_malformed_transposition_heads() {
        // The count is part of the head word; a misshapen word is a
        // dedicated error, not an unknown word.
        let err = parse("<").unwrap_err();
        assert!(err.contains("transposition"), "{err}");
        let err = parse("<x 1").unwrap_err();
        assert!(err.contains("transposition"), "{err}");
        // The count word must be digits only: no sign (the symbol is the
        // direction), no accidentals, no repetition suffix.
        assert!(parse("<-3 1").is_err());
        assert!(parse("<3b 1").is_err());
        assert!(parse("<3x 1").is_err());
        // Mixed or repeated marks, and counts that overflow the TRPO count.
        assert!(parse("<>3 1").is_err());
        assert!(parse(">>>3 1").is_err());
        assert!(parse("<<2731 1").is_err());
        // The wrapped expression is required, like every head.
        let err = parse("<3").unwrap_err();
        assert!(err.contains("expects an expression"), "{err}");
    }

    #[test]
    fn transpose_desugars_inside_let_bodies() {
        // A transposition stored in a function body substitutes like any
        // other head.
        assert_eq!(
            parse("let f a = >2 a\nf 3").unwrap().exprs(),
            parse(">2 3").unwrap().exprs()
        );
    }

    fn major(deg: i16) -> Expr {
        chord(major_spec(), note(deg, 0))
    }

    fn minor(deg: i16) -> Expr {
        chord(minor_spec(), note(deg, 0))
    }

    /// A major triad spec (`0_4_7`), the shape of the prelude's `M`/`I`.
    fn major_spec() -> Vec<i16> {
        vec![0, 4, 7]
    }

    /// A minor triad spec (`0_3_7`), the shape of the prelude's `m`/`i`.
    fn minor_spec() -> Vec<i16> {
        vec![0, 3, 7]
    }

    /// A major seventh spec (`0_4_7_11`), the shape of the prelude's `M7`.
    fn maj7_spec() -> Vec<i16> {
        vec![0, 4, 7, 11]
    }

    fn chord(spec: Vec<i16>, inner: Expr) -> Expr {
        Expr::Chord(Chord {
            spec,
            inner: Box::new(inner),
        })
    }

    fn n(degree: i16, accidental: i8) -> NoteTok {
        NoteTok { degree, accidental }
    }

    fn note(degree: i16, accidental: i8) -> Expr {
        Expr::Literal(Literal::Notes(vec![NoteTok { degree, accidental }], None))
    }
}
