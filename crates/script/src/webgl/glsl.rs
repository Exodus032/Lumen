//! GLSL ES 1.00 and 3.00 front end: preprocessor, lexer, parser, type
//! checker and bytecode generation for the CPU shader VM in [`super::vm`].
//!
//! The supported language is what real pages use: attributes/`in`,
//! uniforms (also std140 uniform blocks), varyings/`in`/`out` (`flat`),
//! fragment outputs with `layout(location)`, consts, user functions,
//! if/for/while/do/switch, swizzles, constructors (also array
//! constructors), signed and unsigned integers, square and non-square
//! matrices and the built-in function library including the ES 3.00
//! texture functions. Vectors and matrices are column-major, like GLSL.

use std::collections::HashMap;

use super::lanes::from_i32;
use super::lower::{binary_code, conversion, unary_code};
use super::state::DRAW_BUFFERS;
use super::vm::{
    Base, BinOp, BlockLeaf, BlockMember, Builtin, BuiltinFn, Compiled, Dim, FragOutput, Func,
    Instr, SamplerRet, Stage, StructDef, TexCall, TexOp, Ty, UnOp, UniformBlock, VarDecl,
    vector_of,
};

/// Array length placeholder of an unsized declaration (`float a[] = …`).
const UNSIZED: u32 = u32::MAX;

// Limits of one shader: a page must not be able to exhaust the memory or
// the stack of the process with a small source.

/// Bytes of source text, and of text macros may expand to.
const MAX_SOURCE: usize = 4 << 20;
const MAX_EXPANSION: usize = 2 << 20;
/// Work of one `#if` expression (operators, macros).
const MAX_CONDITION_STEPS: u32 = 10_000;
/// Nested statements, parentheses, calls and prefix operators.
const MAX_NESTING: u32 = 512;
/// Operators on top of each other in one expression (ANGLE's limit).
const MAX_EXPRESSION_HEIGHT: u32 = 256;
/// Structs in structs (the limit of WebGL).
const MAX_STRUCT_NESTING: u32 = 4;
/// Slots of one variable (a uniform block of the largest size).
const MAX_TYPE_SLOTS: usize = 16_384;
/// Slots of all plain globals, varyings, uniforms and constants, and of
/// the variables of one function.
const MAX_GLOBAL_SLOTS: u32 = 16_384;
const MAX_VARYING_SLOTS: u32 = 4096;
const MAX_UNIFORM_SLOTS: u32 = 1 << 19;
const MAX_CONST_SLOTS: usize = 1 << 20;
const MAX_LOCAL_SLOTS: u32 = 65_536;
const MAX_FUNCTIONS: usize = 4096;
/// Instructions of one function.
const MAX_INSTRUCTIONS: usize = 400_000;

/// Reject types without a size and types larger than any variable may be.
fn check_size(ty: Ty, name: &str) -> Result<(), String> {
    if ty.array == UNSIZED {
        return Err(format!("'{name}' has no array size"));
    }
    if ty.slots() > MAX_TYPE_SLOTS {
        return Err(format!("'{name}' : type is too large"));
    }
    Ok(())
}

// --- preprocessor -----------------------------------------------------------

struct Macro {
    params: Option<Vec<String>>,
    body: String,
}

/// Preprocess `source`; returns the expanded text and the language version
/// (100 or 300 for `#version 300 es`).
fn preprocess(source: &str) -> Result<(String, u32), String> {
    if source.len() > MAX_SOURCE {
        return Err("the shader source is too long".to_string());
    }
    // Line splicing first, then comments (so a comment cannot hide a splice).
    let spliced = source.replace("\\\r\n", "").replace("\\\n", "");
    let stripped = strip_comments(&spliced);
    let version = stripped
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .and_then(|l| l.strip_prefix('#'))
        .map(str::trim_start)
        .and_then(|l| l.strip_prefix("version"))
        .map(|rest| {
            if rest.trim_start().starts_with("300") {
                300
            } else {
                100
            }
        })
        .unwrap_or(100);
    let mut defines: HashMap<String, Macro> = HashMap::new();
    for (name, value) in [
        ("GL_ES", "1".to_string()),
        ("__VERSION__", version.to_string()),
        ("GL_FRAGMENT_PRECISION_HIGH", "1".to_string()),
    ] {
        defines.insert(
            name.to_string(),
            Macro {
                params: None,
                body: value,
            },
        );
    }
    // (parent_active, branch_taken, this_active)
    let mut stack: Vec<(bool, bool, bool)> = Vec::new();
    let mut out = String::with_capacity(stripped.len());
    let mut budget = MAX_EXPANSION;
    for raw_line in stripped.lines() {
        let line = raw_line.trim_start();
        if let Some(rest) = line.strip_prefix('#') {
            let dir = rest.trim_start();
            let mut parts = dir.splitn(2, char::is_whitespace);
            let name = parts.next().unwrap_or("");
            let arg = parts.next().unwrap_or("").trim_start();
            match name {
                "define" if active(&stack) => define_macro(&mut defines, arg),
                "undef" if active(&stack) => {
                    if let Some(name) = ident_at(arg, 0).map(|(n, _)| n) {
                        defines.remove(&name);
                    }
                }
                "ifdef" | "ifndef" => {
                    let defined = ident_at(arg, 0)
                        .map(|(n, _)| defines.contains_key(&n))
                        .unwrap_or(false);
                    let cond = if name == "ifdef" { defined } else { !defined };
                    let parent = active(&stack);
                    stack.push((parent, cond, parent && cond));
                }
                "if" => {
                    let parent = active(&stack);
                    let cond = if parent {
                        eval_pp_expr(arg, &defines)? != 0
                    } else {
                        false
                    };
                    stack.push((parent, cond, parent && cond));
                }
                "elif" => {
                    if let Some(top) = stack.last_mut() {
                        let (parent, taken, _) = *top;
                        let cond = parent && !taken && eval_pp_expr(arg, &defines)? != 0;
                        *top = (parent, taken || cond, cond);
                    }
                }
                "else" => {
                    if let Some(top) = stack.last_mut() {
                        let (parent, taken, _) = *top;
                        *top = (parent, true, parent && !taken);
                    }
                }
                "endif" => {
                    stack.pop();
                }
                "error" if active(&stack) => return Err(format!("#error {arg}")),
                // version / extension / line / pragma: accepted and ignored.
                _ => {}
            }
            out.push('\n');
            continue;
        }
        if active(&stack) {
            out.push_str(&expand_macros(raw_line, &defines, 0, &mut budget)?);
        }
        out.push('\n');
    }
    Ok((out, version))
}

fn active(stack: &[(bool, bool, bool)]) -> bool {
    stack.last().map(|s| s.2).unwrap_or(true)
}

fn define_macro(defines: &mut HashMap<String, Macro>, rest: &str) {
    let Some((name, end)) = ident_at(rest, 0) else {
        return;
    };
    let after = &rest[end..];
    if after.starts_with('(') {
        // Function-like macro.
        let mut params = Vec::new();
        let mut i = 1;
        let bytes = after.as_bytes();
        loop {
            while i < bytes.len() && (bytes[i] as char).is_whitespace() {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b')' {
                i += 1;
                break;
            }
            match ident_at(after, i) {
                Some((p, e)) => {
                    params.push(p);
                    i = e;
                }
                None => break,
            }
            while i < bytes.len() && (bytes[i] as char).is_whitespace() {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b',' {
                i += 1;
            }
        }
        defines.insert(
            name,
            Macro {
                params: Some(params),
                body: after[i..].trim().to_string(),
            },
        );
    } else {
        defines.insert(
            name,
            Macro {
                params: None,
                body: after.trim().to_string(),
            },
        );
    }
}

fn active_macro<'a>(defines: &'a HashMap<String, Macro>, name: &str) -> Option<&'a Macro> {
    defines.get(name)
}

/// `text` with its macros expanded; `budget` bytes of expansion remain.
fn expand_macros(
    text: &str,
    defines: &HashMap<String, Macro>,
    depth: u32,
    budget: &mut usize,
) -> Result<String, String> {
    let spend = |budget: &mut usize, n: usize| match budget.checked_sub(n + 1) {
        Some(rest) => {
            *budget = rest;
            Ok(())
        }
        None => Err("macro expansion is too large".to_string()),
    };
    if depth > 32 {
        return Ok(text.to_string());
    }
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    let bytes = text.as_bytes();
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c == '_' || c.is_ascii_alphabetic() {
            let start = i;
            while i < bytes.len()
                && ((bytes[i] as char) == '_' || (bytes[i] as char).is_ascii_alphanumeric())
            {
                i += 1;
            }
            let name = &text[start..i];
            if let Some(mac) = active_macro(defines, name) {
                match &mac.params {
                    None => {
                        spend(budget, mac.body.len())?;
                        out.push_str(&expand_macros(&mac.body, defines, depth + 1, budget)?);
                    }
                    Some(params) => {
                        // Only expand when called with `(`.
                        let mut j = i;
                        while j < bytes.len() && (bytes[j] as char).is_whitespace() {
                            j += 1;
                        }
                        if j < bytes.len() && bytes[j] == b'(' {
                            let (args, end) = parse_macro_args(text, j + 1);
                            spend(budget, end - j)?;
                            let mut body = String::new();
                            let mut k = 0usize;
                            let bbytes = mac.body.as_bytes();
                            while k < bbytes.len() {
                                let ch = bbytes[k] as char;
                                if ch == '_' || ch.is_ascii_alphabetic() {
                                    let s = k;
                                    while k < bbytes.len()
                                        && ((bbytes[k] as char) == '_'
                                            || (bbytes[k] as char).is_ascii_alphanumeric())
                                    {
                                        k += 1;
                                    }
                                    let word = &mac.body[s..k];
                                    if let Some(pos) = params.iter().position(|p| p == word) {
                                        let arg = args.get(pos).map_or("", String::as_str);
                                        spend(budget, arg.len())?;
                                        body.push_str(arg);
                                    } else {
                                        body.push_str(word);
                                    }
                                } else {
                                    body.push(ch);
                                    k += 1;
                                }
                            }
                            spend(budget, body.len())?;
                            out.push_str(&expand_macros(&body, defines, depth + 1, budget)?);
                            i = end;
                            continue;
                        }
                        out.push_str(name);
                    }
                }
            } else {
                out.push_str(name);
            }
        } else {
            out.push(c);
            i += 1;
        }
    }
    Ok(out)
}

fn parse_macro_args(text: &str, mut i: usize) -> (Vec<String>, usize) {
    let bytes = text.as_bytes();
    let mut args = Vec::new();
    let mut current = String::new();
    let mut depth = 0i32;
    while i < bytes.len() {
        let c = bytes[i] as char;
        match c {
            '(' => {
                depth += 1;
                current.push(c);
            }
            ')' => {
                if depth == 0 {
                    i += 1;
                    break;
                }
                depth -= 1;
                current.push(c);
            }
            ',' if depth == 0 => {
                args.push(current.trim().to_string());
                current.clear();
            }
            _ => current.push(c),
        }
        i += 1;
    }
    if !current.trim().is_empty() || !args.is_empty() {
        args.push(current.trim().to_string());
    }
    (args, i)
}

fn eval_pp_expr(expr: &str, defines: &HashMap<String, Macro>) -> Result<i64, String> {
    let mut p = PpExpr {
        text: expr.trim().as_bytes(),
        pos: 0,
        defines,
        steps: MAX_CONDITION_STEPS,
        depth: 0,
    };
    let v = p.parse_or();
    if p.steps == 0 {
        return Err("preprocessor expression is too complex".to_string());
    }
    Ok(v)
}

struct PpExpr<'a> {
    text: &'a [u8],
    pos: usize,
    defines: &'a HashMap<String, Macro>,
    /// Operands that may still be read (0: given up).
    steps: u32,
    /// Prefix operators, parentheses and macros around the operand.
    depth: u32,
}

impl PpExpr<'_> {
    fn skip(&mut self) {
        while self.pos < self.text.len() && (self.text[self.pos] as char).is_whitespace() {
            self.pos += 1;
        }
    }
    fn eat(&mut self, op: &str) -> bool {
        self.skip();
        if self.text[self.pos..].starts_with(op.as_bytes()) {
            self.pos += op.len();
            true
        } else {
            false
        }
    }
    fn parse_or(&mut self) -> i64 {
        let mut v = self.parse_and();
        while self.eat("||") {
            let r = self.parse_and();
            v = ((v != 0) || (r != 0)) as i64;
        }
        v
    }
    fn parse_and(&mut self) -> i64 {
        let mut v = self.parse_bitor();
        while self.eat("&&") {
            let r = self.parse_bitor();
            v = ((v != 0) && (r != 0)) as i64;
        }
        v
    }
    /// Eat a one-character operator that is not the start of its doubled
    /// form (`&` vs `&&`, `|` vs `||`).
    fn eat_single(&mut self, op: &str) -> bool {
        self.skip();
        let rest = &self.text[self.pos..];
        if rest.starts_with(op.as_bytes()) && !rest[op.len()..].starts_with(op.as_bytes()) {
            self.pos += op.len();
            true
        } else {
            false
        }
    }
    fn parse_bitor(&mut self) -> i64 {
        let mut v = self.parse_bitxor();
        while self.eat_single("|") {
            v |= self.parse_bitxor();
        }
        v
    }
    fn parse_bitxor(&mut self) -> i64 {
        let mut v = self.parse_bitand();
        while self.eat("^") {
            v ^= self.parse_bitand();
        }
        v
    }
    fn parse_bitand(&mut self) -> i64 {
        let mut v = self.parse_eq();
        while self.eat_single("&") {
            v &= self.parse_eq();
        }
        v
    }
    fn parse_eq(&mut self) -> i64 {
        let mut v = self.parse_rel();
        loop {
            if self.eat("==") {
                v = (v == self.parse_rel()) as i64;
            } else if self.eat("!=") {
                v = (v != self.parse_rel()) as i64;
            } else {
                break;
            }
        }
        v
    }
    fn parse_rel(&mut self) -> i64 {
        let mut v = self.parse_shift();
        loop {
            if self.eat("<=") {
                v = (v <= self.parse_shift()) as i64;
            } else if self.eat(">=") {
                v = (v >= self.parse_shift()) as i64;
            } else if self.eat("<") {
                v = (v < self.parse_shift()) as i64;
            } else if self.eat(">") {
                v = (v > self.parse_shift()) as i64;
            } else {
                break;
            }
        }
        v
    }
    fn parse_shift(&mut self) -> i64 {
        let mut v = self.parse_add();
        loop {
            if self.eat("<<") {
                v <<= self.parse_add() & 63;
            } else if self.eat(">>") {
                v >>= self.parse_add() & 63;
            } else {
                break;
            }
        }
        v
    }
    fn parse_add(&mut self) -> i64 {
        let mut v = self.parse_mul();
        loop {
            if self.eat("+") {
                v = v.wrapping_add(self.parse_mul());
            } else if self.eat("-") {
                v = v.wrapping_sub(self.parse_mul());
            } else {
                break;
            }
        }
        v
    }
    fn parse_mul(&mut self) -> i64 {
        let mut v = self.parse_unary();
        loop {
            if self.eat("*") {
                v = v.wrapping_mul(self.parse_unary());
            } else if self.eat("/") {
                let r = self.parse_unary();
                v = v.checked_div(r).unwrap_or(0);
            } else if self.eat("%") {
                let r = self.parse_unary();
                v = v.checked_rem(r).unwrap_or(0);
            } else {
                break;
            }
        }
        v
    }
    fn parse_unary(&mut self) -> i64 {
        if self.steps <= 1 || self.depth >= MAX_NESTING {
            self.steps = 0;
            self.pos = self.text.len();
            return 0;
        }
        self.steps -= 1;
        self.depth += 1;
        let v = if self.eat("!") {
            (self.parse_unary() == 0) as i64
        } else if self.eat("~") {
            !self.parse_unary()
        } else if self.eat("-") {
            self.parse_unary().wrapping_neg()
        } else if self.eat("+") {
            self.parse_unary()
        } else {
            self.parse_primary()
        };
        self.depth -= 1;
        v
    }
    fn parse_primary(&mut self) -> i64 {
        self.skip();
        if self.eat("(") {
            let v = self.parse_or();
            self.eat(")");
            return v;
        }
        if self.pos < self.text.len() && (self.text[self.pos] as char).is_ascii_alphabetic() {
            let start = self.pos;
            while self.pos < self.text.len()
                && ((self.text[self.pos] as char) == '_'
                    || (self.text[self.pos] as char).is_ascii_alphanumeric())
            {
                self.pos += 1;
            }
            let word = std::str::from_utf8(&self.text[start..self.pos]).unwrap_or("");
            let mut after = self.pos;
            while after < self.text.len() && (self.text[after] as char).is_whitespace() {
                after += 1;
            }
            if word == "defined" {
                self.pos = after;
                let paren = self.eat("(");
                let value = if let Some((name, end)) =
                    ident_at(std::str::from_utf8(&self.text[self.pos..]).unwrap_or(""), 0)
                {
                    self.pos += end;
                    self.defines.contains_key(&name) as i64
                } else {
                    0
                };
                if paren {
                    self.eat(")");
                }
                return value;
            }
            if let Some(mac) = self.defines.get(word).filter(|m| m.params.is_none()) {
                if let Ok(v) = mac.body.trim().parse::<i64>() {
                    return v;
                }
                let mut inner = PpExpr {
                    text: mac.body.trim().as_bytes(),
                    pos: 0,
                    defines: self.defines,
                    steps: self.steps,
                    depth: self.depth,
                };
                let v = inner.parse_or();
                self.steps = inner.steps;
                return v;
            }
            return 0;
        }
        let start = self.pos;
        while self.pos < self.text.len()
            && ((self.text[self.pos] as char).is_ascii_alphanumeric()
                || self.text[self.pos] == b'.'
                || self.text[self.pos] == b'x'
                || self.text[self.pos] == b'X')
        {
            self.pos += 1;
        }
        let raw = std::str::from_utf8(&self.text[start..self.pos]).unwrap_or("0");
        if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
            return i64::from_str_radix(hex, 16).unwrap_or(0);
        }
        raw.trim_end_matches(['u', 'U', 'f', 'F'])
            .parse::<f64>()
            .map(|v| v as i64)
            .unwrap_or(0)
    }
}

fn strip_comments(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '/' && chars.peek() == Some(&'/') {
            while let Some(&n) = chars.peek() {
                if n == '\n' {
                    break;
                }
                chars.next();
            }
            out.push(' ');
        } else if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            out.push(' ');
            let mut prev = '\0';
            for n in chars.by_ref() {
                if n == '\n' {
                    out.push('\n');
                }
                if prev == '*' && n == '/' {
                    out.push(' ');
                    break;
                }
                prev = n;
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn ident_at(text: &str, start: usize) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let mut i = start;
    while i < bytes.len() && (bytes[i] as char).is_whitespace() {
        i += 1;
    }
    if i >= bytes.len() {
        return None;
    }
    let c = bytes[i] as char;
    if c != '_' && !c.is_ascii_alphabetic() {
        return None;
    }
    let s = i;
    while i < bytes.len()
        && ((bytes[i] as char) == '_' || (bytes[i] as char).is_ascii_alphanumeric())
    {
        i += 1;
    }
    Some((text[s..i].to_string(), i))
}

// --- lexer ------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    Int(i32),
    UInt(u32),
    Float(f32),
    Sym(&'static str),
    Eof,
}

const SYMBOLS: &[&str] = &[
    "<<=", ">>=", "++", "--", "+=", "-=", "*=", "/=", "%=", "==", "!=", "<=", ">=", "&&", "||",
    "^^", "<<", ">>", "&=", "|=", "^=", "(", ")", "{", "}", "[", "]", ";", ",", ".", "+", "-", "*",
    "/", "%", "<", ">", "!", "~", "&", "|", "^", "?", ":", "=",
];

fn lex(source: &str) -> Result<Vec<Tok>, String> {
    let bytes = source.as_bytes();
    let mut toks = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '\n' {
            i += 1;
            continue;
        }
        if c == '_' || c.is_ascii_alphabetic() {
            let start = i;
            while i < bytes.len()
                && ((bytes[i] as char) == '_' || (bytes[i] as char).is_ascii_alphanumeric())
            {
                i += 1;
            }
            toks.push(Tok::Ident(source[start..i].to_string()));
            continue;
        }
        if c.is_ascii_digit()
            || (c == '.' && i + 1 < bytes.len() && (bytes[i + 1] as char).is_ascii_digit())
        {
            let start = i;
            let mut is_float = false;
            if c == '0' && i + 1 < bytes.len() && (bytes[i + 1] == b'x' || bytes[i + 1] == b'X') {
                i += 2;
                while i < bytes.len() && (bytes[i] as char).is_ascii_hexdigit() {
                    i += 1;
                }
                let txt = &source[start + 2..i];
                let v = i64::from_str_radix(txt, 16).unwrap_or(0) as u32;
                let unsigned = i < bytes.len() && matches!(bytes[i], b'u' | b'U');
                toks.push(if unsigned {
                    Tok::UInt(v)
                } else {
                    Tok::Int(v as i32)
                });
                while i < bytes.len() && matches!(bytes[i], b'u' | b'U' | b'l' | b'L') {
                    i += 1;
                }
                continue;
            }
            while i < bytes.len() && (bytes[i] as char).is_ascii_digit() {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'.' {
                is_float = true;
                i += 1;
                while i < bytes.len() && (bytes[i] as char).is_ascii_digit() {
                    i += 1;
                }
            }
            if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
                is_float = true;
                i += 1;
                if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
                    i += 1;
                }
                while i < bytes.len() && (bytes[i] as char).is_ascii_digit() {
                    i += 1;
                }
            }
            let txt = &source[start..i];
            let unsigned = !is_float && i < bytes.len() && matches!(bytes[i], b'u' | b'U');
            let float_suffix = i < bytes.len() && matches!(bytes[i], b'f' | b'F');
            while i < bytes.len() && matches!(bytes[i], b'u' | b'U' | b'f' | b'F' | b'l' | b'L') {
                i += 1;
            }
            if is_float || float_suffix {
                toks.push(Tok::Float(txt.parse::<f32>().unwrap_or(0.0)));
            } else if unsigned {
                toks.push(Tok::UInt(txt.parse::<u64>().unwrap_or(0) as u32));
            } else if txt.len() > 1 && txt.starts_with('0') {
                // Octal.
                toks.push(Tok::Int(i64::from_str_radix(txt, 8).unwrap_or(0) as i32));
            } else {
                toks.push(Tok::Int(txt.parse::<i64>().unwrap_or(0) as i32));
            }
            continue;
        }
        let rest = &source[i..];
        let mut matched = false;
        for sym in SYMBOLS {
            if sym.is_empty() {
                continue;
            }
            if rest.starts_with(sym) {
                toks.push(Tok::Sym(sym));
                i += sym.len();
                matched = true;
                break;
            }
        }
        if matched {
            continue;
        }
        return Err(format!("unexpected character '{c}'"));
    }
    toks.push(Tok::Eof);
    Ok(toks)
}

// --- AST --------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Qual {
    None,
    Const,
    Uniform,
    Attribute,
    Varying,
    /// ES 3.00 `in` (vertex: attribute, fragment: varying).
    In,
    /// ES 3.00 `out` (vertex: varying, fragment: output).
    Out,
}

#[derive(Clone, Debug)]
enum RawExpr {
    Float(f32),
    Int(i32),
    UInt(u32),
    Bool(bool),
    Name(String),
    Unary(UnOp, Box<RawExpr>),
    Binary(BinOp, Box<RawExpr>, Box<RawExpr>),
    Assign(Option<BinOp>, Box<RawExpr>, Box<RawExpr>),
    Ternary(Box<RawExpr>, Box<RawExpr>, Box<RawExpr>),
    Call(String, Vec<RawExpr>),
    /// `T[n](…)` (`n` may be [`UNSIZED`]).
    ArrayCtor(Ty, u32, Vec<RawExpr>),
    /// `array.length()`.
    Length(Box<RawExpr>),
    Field(Box<RawExpr>, String),
    Index(Box<RawExpr>, Box<RawExpr>),
    Incr(bool, Box<RawExpr>, bool),
    Comma(Box<RawExpr>, Box<RawExpr>),
}

#[derive(Clone, Debug)]
enum SwitchItem {
    /// `case X:` (`None`: `default:`).
    Case(Option<RawExpr>),
    Stmt(RawStmt),
}

#[derive(Clone, Debug)]
enum RawStmt {
    Decl {
        ty: Ty,
        name: String,
        init: Option<RawExpr>,
    },
    /// Several declarators of one declaration statement (same scope).
    Decls(Vec<RawStmt>),
    Expr(RawExpr),
    Block(Vec<RawStmt>),
    If(RawExpr, Box<RawStmt>, Option<Box<RawStmt>>),
    For(
        Option<Box<RawStmt>>,
        Option<RawExpr>,
        Option<RawExpr>,
        Box<RawStmt>,
    ),
    While(RawExpr, Box<RawStmt>),
    DoWhile(Box<RawStmt>, RawExpr),
    Switch(RawExpr, Vec<SwitchItem>),
    Return(Option<RawExpr>),
    Break,
    Continue,
    Discard,
    Empty,
}

#[derive(Clone, Debug)]
struct RawFn {
    name: String,
    ret: Ty,
    params: Vec<(String, Ty, bool)>,
    body: Option<Vec<RawStmt>>,
}

#[derive(Clone, Debug)]
struct RawGlobal {
    qual: Qual,
    ty: Ty,
    name: String,
    init: Option<RawExpr>,
    location: Option<u32>,
    flat: bool,
}

#[derive(Clone, Debug)]
struct RawStruct {
    name: String,
    ty: Ty,
    fields: Vec<(String, Ty)>,
}

/// `uniform Name { fields } instance;`
#[derive(Clone, Debug)]
struct RawBlock {
    name: String,
    instance: Option<String>,
    fields: Vec<(String, Ty)>,
}

struct Ast {
    globals: Vec<RawGlobal>,
    funcs: Vec<RawFn>,
    structs: Vec<RawStruct>,
    blocks: Vec<RawBlock>,
}

/// Qualifiers in front of a declaration.
#[derive(Default)]
struct Quals {
    qual: Option<Qual>,
    location: Option<u32>,
    flat: bool,
    invariant: bool,
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
    structs: Vec<RawStruct>,
    struct_types: HashMap<String, Ty>,
    /// Constants known while parsing (array sizes).
    const_syms: HashMap<String, (u32, Ty)>,
    const_values: Vec<f32>,
    /// Open statements, parentheses, calls, prefix operators and structs.
    nesting: u32,
    struct_nesting: u32,
    /// Struct levels of every struct type.
    struct_depths: Vec<u32>,
    /// Operators on top of each other in the expression just parsed.
    height: u32,
}

impl Parser {
    fn new(toks: Vec<Tok>) -> Parser {
        Parser {
            toks,
            pos: 0,
            structs: Vec::new(),
            struct_types: HashMap::new(),
            const_syms: HashMap::new(),
            const_values: Vec::new(),
            nesting: 0,
            struct_nesting: 0,
            struct_depths: Vec::new(),
            height: 0,
        }
    }

    /// Run `parse` one level deeper.
    fn nested<T>(
        &mut self,
        parse: impl FnOnce(&mut Self) -> Result<T, String>,
    ) -> Result<T, String> {
        if self.nesting >= MAX_NESTING {
            return Err("statements or expressions are nested too deeply".to_string());
        }
        self.nesting += 1;
        let result = parse(self);
        self.nesting -= 1;
        result
    }

    /// The expression just parsed becomes an operand, next to one of height
    /// `other`.
    fn combine(&mut self, other: u32) -> Result<(), String> {
        self.height = self.height.max(other) + 1;
        if self.height > MAX_EXPRESSION_HEIGHT {
            return Err("expression is too complex".to_string());
        }
        Ok(())
    }

    fn peek(&self) -> &Tok {
        self.toks.get(self.pos).unwrap_or(&Tok::Eof)
    }

    fn peek_at(&self, n: usize) -> &Tok {
        self.toks.get(self.pos + n).unwrap_or(&Tok::Eof)
    }

    fn next(&mut self) -> Tok {
        let t = self.peek().clone();
        if self.pos < self.toks.len() {
            self.pos += 1;
        }
        t
    }

    fn at_sym(&self, s: &str) -> bool {
        matches!(self.peek(), Tok::Sym(x) if *x == s)
    }

    fn eat_sym(&mut self, s: &str) -> bool {
        if self.at_sym(s) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_sym(&mut self, s: &str) -> Result<(), String> {
        if self.eat_sym(s) {
            Ok(())
        } else {
            Err(format!("expected '{s}', found {:?}", self.peek()))
        }
    }

    fn at_ident(&self, s: &str) -> bool {
        matches!(self.peek(), Tok::Ident(x) if x == s)
    }

    fn ident(&mut self) -> Result<String, String> {
        match self.next() {
            Tok::Ident(x) => Ok(x),
            t => Err(format!("expected identifier, found {t:?}")),
        }
    }

    fn is_type_name(&self, name: &str) -> bool {
        Base::from_name(name).is_some() || self.struct_types.contains_key(name)
    }

    fn const_int(&self, expr: &RawExpr) -> Result<i32, String> {
        let val = const_eval(expr, &self.const_syms, &self.const_values)?;
        if !matches!(val.ty.base, Base::Int | Base::UInt) {
            return Err("array size is not an integer constant".to_string());
        }
        val.data
            .first()
            .map(|v| v.to_bits() as i32)
            .ok_or_else(|| "array size is not constant".to_string())
    }

    /// Remember a `const` declaration for later constant expressions.
    fn note_const(&mut self, name: &str, ty: Ty, init: Option<&RawExpr>) {
        let Some(init) = init else {
            return;
        };
        if let Ok(val) = const_eval(init, &self.const_syms, &self.const_values) {
            let off = self.const_values.len() as u32;
            let mut val = val;
            val.convert(ty.base.scalar());
            let mut data = val.data;
            if ty.array == UNSIZED || off as usize + ty.slots() > MAX_CONST_SLOTS {
                return;
            }
            data.resize(ty.slots().max(1), 0.0);
            self.const_values.extend_from_slice(&data);
            self.const_syms.insert(name.to_string(), (off, ty));
        }
    }

    /// `[N]` / `[]` after a type or declarator.
    fn array_suffix(&mut self, ty: &mut Ty) -> Result<(), String> {
        if self.eat_sym("[") {
            if self.eat_sym("]") {
                ty.array = UNSIZED;
                return Ok(());
            }
            let size = self.parse_expr()?;
            self.expect_sym("]")?;
            ty.array = self.const_int(&size)?.max(1) as u32;
            check_size(*ty, "array")?;
        }
        Ok(())
    }

    /// Storage, interpolation, precision and layout qualifiers.
    fn parse_quals(&mut self) -> Result<Quals, String> {
        let mut q = Quals::default();
        while let Tok::Ident(word) = self.peek().clone() {
            match word.as_str() {
                "const" => q.qual = Some(Qual::Const),
                "uniform" => q.qual = Some(Qual::Uniform),
                "attribute" => q.qual = Some(Qual::Attribute),
                "varying" => q.qual = Some(Qual::Varying),
                "in" => q.qual = Some(Qual::In),
                "out" => q.qual = Some(Qual::Out),
                "inout" => q.qual = Some(Qual::Out),
                "flat" => q.flat = true,
                "invariant" => q.invariant = true,
                "smooth" | "centroid" | "noperspective" | "highp" | "mediump" | "lowp"
                | "precise" => {}
                "layout" => {
                    self.next();
                    self.expect_sym("(")?;
                    loop {
                        if self.eat_sym(")") {
                            break;
                        }
                        let id = self.ident()?;
                        if self.eat_sym("=") {
                            let value = self.parse_ternary()?;
                            if id == "location" {
                                q.location = Some(self.const_int(&value)?.max(0) as u32);
                            }
                        }
                        if !self.eat_sym(",") {
                            self.expect_sym(")")?;
                            break;
                        }
                    }
                    continue;
                }
                _ => break,
            }
            self.next();
        }
        Ok(q)
    }

    fn parse_shader(&mut self) -> Result<Ast, String> {
        let mut globals = Vec::new();
        let mut funcs = Vec::new();
        let mut blocks = Vec::new();
        loop {
            if matches!(self.peek(), Tok::Eof) {
                break;
            }
            if self.eat_sym(";") {
                continue;
            }
            if self.at_ident("precision") {
                self.next();
                while !self.at_sym(";") && !matches!(self.peek(), Tok::Eof) {
                    self.next();
                }
                self.eat_sym(";");
                continue;
            }
            let quals = self.parse_quals()?;
            let qual = quals.qual.unwrap_or(Qual::None);
            if self.at_sym(";") {
                // `layout(std140) uniform;` and similar defaults.
                self.next();
                continue;
            }
            if quals.invariant
                && matches!(self.peek(), Tok::Ident(_))
                && matches!(self.peek_at(1), Tok::Sym(";") | Tok::Sym(","))
            {
                // `invariant gl_Position;` re-declarations.
                while !self.at_sym(";") && !matches!(self.peek(), Tok::Eof) {
                    self.next();
                }
                self.eat_sym(";");
                continue;
            }
            if qual == Qual::Uniform
                && let Tok::Ident(name) = self.peek().clone()
                && !self.is_type_name(&name)
                && matches!(self.peek_at(1), Tok::Sym("{"))
            {
                blocks.push(self.parse_block()?);
                continue;
            }
            let ty = if self.at_ident("struct") {
                self.parse_struct()?
            } else {
                self.parse_type()?
            };
            if self.at_sym(";") {
                // `struct S {...};` or a stray type.
                self.next();
                continue;
            }
            let name = self.ident()?;
            if self.at_sym("(") {
                check_size(ty, &name)?;
                let params = self.parse_params()?;
                if self.eat_sym(";") {
                    funcs.push(RawFn {
                        name,
                        ret: ty,
                        params,
                        body: None,
                    });
                    continue;
                }
                self.expect_sym("{")?;
                let mut body = Vec::new();
                while !self.at_sym("}") {
                    if matches!(self.peek(), Tok::Eof) {
                        return Err("unterminated function body".to_string());
                    }
                    body.push(self.parse_stmt()?);
                }
                self.expect_sym("}")?;
                funcs.push(RawFn {
                    name,
                    ret: ty,
                    params,
                    body: Some(body),
                });
                continue;
            }
            let mut name = name;
            loop {
                let mut decl_ty = ty;
                self.array_suffix(&mut decl_ty)?;
                let init = if self.eat_sym("=") {
                    Some(self.parse_assign_expr()?)
                } else {
                    None
                };
                if decl_ty.array == UNSIZED
                    && let Some(RawExpr::ArrayCtor(_, n, args)) = &init
                {
                    decl_ty.array = if *n == UNSIZED { args.len() as u32 } else { *n };
                }
                if qual == Qual::Const {
                    self.note_const(&name, decl_ty, init.as_ref());
                }
                globals.push(RawGlobal {
                    qual,
                    ty: decl_ty,
                    name,
                    init,
                    location: quals.location,
                    flat: quals.flat,
                });
                if self.eat_sym(",") {
                    name = self.ident()?;
                    continue;
                }
                if !self.eat_sym(";") {
                    return Err(format!("expected ',', found {:?}", self.peek()));
                }
                break;
            }
        }
        Ok(Ast {
            globals,
            funcs,
            structs: std::mem::take(&mut self.structs),
            blocks,
        })
    }

    /// `Name { members } [instance];` after `uniform`.
    fn parse_block(&mut self) -> Result<RawBlock, String> {
        let name = self.ident()?;
        self.expect_sym("{")?;
        let fields = self.parse_members()?;
        let instance = match self.peek().clone() {
            Tok::Ident(inst) => {
                self.next();
                if self.at_sym("[") {
                    return Err("arrays of uniform blocks are not supported".to_string());
                }
                Some(inst)
            }
            _ => None,
        };
        self.expect_sym(";")?;
        Ok(RawBlock {
            name,
            instance,
            fields,
        })
    }

    /// Member declarations up to and including `}`.
    fn parse_members(&mut self) -> Result<Vec<(String, Ty)>, String> {
        let mut fields = Vec::new();
        while !self.at_sym("}") {
            if matches!(self.peek(), Tok::Eof) {
                return Err("unterminated struct".to_string());
            }
            if self.eat_sym(";") {
                continue;
            }
            self.parse_quals()?;
            let base_ty = if self.at_ident("struct") {
                self.parse_struct()?
            } else {
                self.parse_type()?
            };
            loop {
                let field = self.ident()?;
                let mut ty = base_ty;
                self.array_suffix(&mut ty)?;
                check_size(ty, &field)?;
                fields.push((field, ty));
                if !self.eat_sym(",") {
                    break;
                }
            }
            self.expect_sym(";")?;
        }
        self.expect_sym("}")?;
        Ok(fields)
    }

    /// `struct Name { fields }` (the declarators after it are the caller's).
    fn parse_struct(&mut self) -> Result<Ty, String> {
        self.next();
        let name = match self.peek().clone() {
            Tok::Ident(n) => {
                self.next();
                n
            }
            _ => format!("__anon{}", self.structs.len()),
        };
        self.expect_sym("{")?;
        if self.struct_nesting >= MAX_STRUCT_NESTING {
            return Err("structs are nested too deeply".to_string());
        }
        self.struct_nesting += 1;
        let fields = self.parse_members()?;
        self.struct_nesting -= 1;
        let depth = 1 + fields
            .iter()
            .filter(|f| f.1.is_struct())
            .filter_map(|f| self.struct_depths.get(f.1.struct_id as usize))
            .max()
            .unwrap_or(&0);
        if depth > MAX_STRUCT_NESTING {
            return Err("structs are nested too deeply".to_string());
        }
        let slots: usize = fields.iter().map(|f| f.1.slots()).sum();
        if slots > MAX_TYPE_SLOTS || self.structs.len() >= usize::from(u16::MAX) {
            return Err(format!("struct '{name}' is too large"));
        }
        let ty = Ty::structure(self.structs.len() as u16, slots as u16);
        self.struct_depths.push(depth);
        self.structs.push(RawStruct {
            name: name.clone(),
            ty,
            fields,
        });
        self.struct_types.insert(name, ty);
        Ok(ty)
    }

    /// A type name, optionally followed by an array size (`float[3]`).
    fn parse_type(&mut self) -> Result<Ty, String> {
        let name = self.ident()?;
        let mut ty = if let Some(base) = Base::from_name(&name) {
            Ty::new(base)
        } else if let Some(ty) = self.struct_types.get(&name) {
            *ty
        } else {
            return Err(format!("unknown type '{name}'"));
        };
        self.array_suffix(&mut ty)?;
        Ok(ty)
    }

    fn parse_params(&mut self) -> Result<Vec<(String, Ty, bool)>, String> {
        self.expect_sym("(")?;
        let mut params = Vec::new();
        if self.eat_sym(")") {
            return Ok(params);
        }
        if self.at_ident("void") && matches!(self.peek_at(1), Tok::Sym(")")) {
            self.next();
            self.expect_sym(")")?;
            return Ok(params);
        }
        loop {
            let mut out = false;
            loop {
                match self.peek() {
                    Tok::Ident(q)
                        if matches!(
                            q.as_str(),
                            "in" | "out" | "inout" | "const" | "highp" | "mediump" | "lowp"
                        ) =>
                    {
                        if q == "out" || q == "inout" {
                            out = true;
                        }
                        self.next();
                    }
                    _ => break,
                }
            }
            let mut ty = self.parse_type()?;
            let name = match self.peek().clone() {
                Tok::Ident(n) => {
                    self.next();
                    n
                }
                // Unnamed parameter (prototypes).
                _ => String::new(),
            };
            self.array_suffix(&mut ty)?;
            check_size(ty, "parameter")?;
            params.push((name, ty, out));
            if self.eat_sym(",") {
                continue;
            }
            self.expect_sym(")")?;
            break;
        }
        Ok(params)
    }

    fn parse_stmt(&mut self) -> Result<RawStmt, String> {
        self.nested(Self::parse_stmt_here)
    }

    fn parse_stmt_here(&mut self) -> Result<RawStmt, String> {
        if self.eat_sym("{") {
            let mut body = Vec::new();
            while !self.at_sym("}") {
                if matches!(self.peek(), Tok::Eof) {
                    return Err("unterminated block".to_string());
                }
                body.push(self.parse_stmt()?);
            }
            self.expect_sym("}")?;
            return Ok(RawStmt::Block(body));
        }
        if self.eat_sym(";") {
            return Ok(RawStmt::Empty);
        }
        if self.at_ident("if") {
            self.next();
            self.expect_sym("(")?;
            let cond = self.parse_expr()?;
            self.expect_sym(")")?;
            let then = Box::new(self.parse_stmt()?);
            let otherwise = if self.at_ident("else") {
                self.next();
                Some(Box::new(self.parse_stmt()?))
            } else {
                None
            };
            return Ok(RawStmt::If(cond, then, otherwise));
        }
        if self.at_ident("for") {
            self.next();
            self.expect_sym("(")?;
            let init = if self.eat_sym(";") {
                None
            } else if self.starts_decl() {
                Some(Box::new(self.parse_local_decl()?))
            } else {
                let e = self.parse_expr()?;
                self.expect_sym(";")?;
                Some(Box::new(RawStmt::Expr(e)))
            };
            let cond = if self.eat_sym(";") {
                None
            } else {
                let e = self.parse_expr()?;
                self.expect_sym(";")?;
                Some(e)
            };
            let step = if self.at_sym(")") {
                None
            } else {
                Some(self.parse_expr()?)
            };
            self.expect_sym(")")?;
            let body = Box::new(self.parse_stmt()?);
            return Ok(RawStmt::For(init, cond, step, body));
        }
        if self.at_ident("while") {
            self.next();
            self.expect_sym("(")?;
            let cond = self.parse_expr()?;
            self.expect_sym(")")?;
            let body = Box::new(self.parse_stmt()?);
            return Ok(RawStmt::While(cond, body));
        }
        if self.at_ident("do") {
            self.next();
            let body = Box::new(self.parse_stmt()?);
            if !self.at_ident("while") {
                return Err("expected 'while' after do block".to_string());
            }
            self.next();
            self.expect_sym("(")?;
            let cond = self.parse_expr()?;
            self.expect_sym(")")?;
            self.expect_sym(";")?;
            return Ok(RawStmt::DoWhile(body, cond));
        }
        if self.at_ident("switch") {
            self.next();
            self.expect_sym("(")?;
            let selector = self.parse_expr()?;
            self.expect_sym(")")?;
            self.expect_sym("{")?;
            let mut items = Vec::new();
            while !self.at_sym("}") {
                if matches!(self.peek(), Tok::Eof) {
                    return Err("unterminated switch".to_string());
                }
                if self.at_ident("case") {
                    self.next();
                    let value = self.parse_expr()?;
                    self.expect_sym(":")?;
                    items.push(SwitchItem::Case(Some(value)));
                } else if self.at_ident("default") {
                    self.next();
                    self.expect_sym(":")?;
                    items.push(SwitchItem::Case(None));
                } else {
                    items.push(SwitchItem::Stmt(self.parse_stmt()?));
                }
            }
            self.expect_sym("}")?;
            return Ok(RawStmt::Switch(selector, items));
        }
        if self.at_ident("return") {
            self.next();
            let value = if self.at_sym(";") {
                None
            } else {
                Some(self.parse_expr()?)
            };
            self.expect_sym(";")?;
            return Ok(RawStmt::Return(value));
        }
        if self.at_ident("break") {
            self.next();
            self.expect_sym(";")?;
            return Ok(RawStmt::Break);
        }
        if self.at_ident("continue") {
            self.next();
            self.expect_sym(";")?;
            return Ok(RawStmt::Continue);
        }
        if self.at_ident("discard") {
            self.next();
            self.expect_sym(";")?;
            return Ok(RawStmt::Discard);
        }
        if self.starts_decl() {
            return self.parse_local_decl();
        }
        let e = self.parse_expr()?;
        self.expect_sym(";")?;
        Ok(RawStmt::Expr(e))
    }

    fn starts_decl(&self) -> bool {
        match self.peek() {
            Tok::Ident(name) => {
                if matches!(
                    name.as_str(),
                    "const" | "highp" | "mediump" | "lowp" | "struct" | "precise"
                ) {
                    return true;
                }
                let is_type = Base::from_name(name).is_some_and(|b| b != Base::Void)
                    || self.struct_types.contains_key(name);
                // `vec3(…);` and `float[2](…)` are expressions.
                is_type
                    && match self.peek_at(1) {
                        Tok::Ident(_) => true,
                        Tok::Sym("[") => self.array_type_then_ident(),
                        _ => false,
                    }
            }
            _ => false,
        }
    }

    /// `T[expr] name` (a declaration) rather than `T[expr](…)`.
    fn array_type_then_ident(&self) -> bool {
        let mut i = 2;
        let mut depth = 1;
        while depth > 0 {
            match self.peek_at(i) {
                Tok::Sym("[") => depth += 1,
                Tok::Sym("]") => depth -= 1,
                Tok::Eof => return false,
                _ => {}
            }
            i += 1;
        }
        matches!(self.peek_at(i), Tok::Ident(_))
    }

    fn parse_local_decl(&mut self) -> Result<RawStmt, String> {
        let mut is_const = false;
        loop {
            match self.peek() {
                Tok::Ident(q)
                    if matches!(
                        q.as_str(),
                        "const" | "highp" | "mediump" | "lowp" | "precise"
                    ) =>
                {
                    is_const |= q == "const";
                    self.next();
                }
                _ => break,
            }
        }
        let ty = if self.at_ident("struct") {
            self.parse_struct()?
        } else {
            self.parse_type()?
        };
        if self.eat_sym(";") {
            return Ok(RawStmt::Empty);
        }
        let mut name = self.ident()?;
        let mut decls = Vec::new();
        loop {
            let mut dty = ty;
            self.array_suffix(&mut dty)?;
            let init = if self.eat_sym("=") {
                Some(self.parse_assign_expr()?)
            } else {
                None
            };
            if dty.array == UNSIZED
                && let Some(RawExpr::ArrayCtor(_, n, args)) = &init
            {
                dty.array = if *n == UNSIZED { args.len() as u32 } else { *n };
            }
            if is_const {
                self.note_const(&name, dty, init.as_ref());
            }
            decls.push(RawStmt::Decl {
                ty: dty,
                name,
                init,
            });
            if self.eat_sym(",") {
                name = self.ident()?;
                continue;
            }
            self.expect_sym(";")?;
            break;
        }
        if decls.len() == 1 {
            Ok(decls.pop().unwrap())
        } else {
            Ok(RawStmt::Decls(decls))
        }
    }

    fn parse_expr(&mut self) -> Result<RawExpr, String> {
        let mut e = self.parse_assign_expr()?;
        while self.eat_sym(",") {
            let height = self.height;
            let r = self.parse_assign_expr()?;
            self.combine(height)?;
            e = RawExpr::Comma(Box::new(e), Box::new(r));
        }
        Ok(e)
    }

    fn parse_assign_expr(&mut self) -> Result<RawExpr, String> {
        self.nested(Self::parse_assign_here)
    }

    fn parse_assign_here(&mut self) -> Result<RawExpr, String> {
        let lhs = self.parse_ternary()?;
        let op = if self.at_sym("=") {
            None
        } else if self.at_sym("+=") {
            Some(BinOp::Add)
        } else if self.at_sym("-=") {
            Some(BinOp::Sub)
        } else if self.at_sym("*=") {
            Some(BinOp::Mul)
        } else if self.at_sym("/=") {
            Some(BinOp::Div)
        } else if self.at_sym("%=") {
            Some(BinOp::Mod)
        } else if self.at_sym("<<=") {
            Some(BinOp::Shl)
        } else if self.at_sym(">>=") {
            Some(BinOp::Shr)
        } else if self.at_sym("&=") {
            Some(BinOp::BitAnd)
        } else if self.at_sym("|=") {
            Some(BinOp::BitOr)
        } else if self.at_sym("^=") {
            Some(BinOp::BitXor)
        } else {
            return Ok(lhs);
        };
        self.next();
        let height = self.height;
        let rhs = self.parse_assign_expr()?;
        self.combine(height)?;
        Ok(RawExpr::Assign(op, Box::new(lhs), Box::new(rhs)))
    }

    fn parse_ternary(&mut self) -> Result<RawExpr, String> {
        let cond = self.parse_binary(0)?;
        if self.eat_sym("?") {
            let height = self.height;
            let a = self.parse_assign_expr()?;
            self.combine(height)?;
            self.expect_sym(":")?;
            let height = self.height;
            let b = self.parse_assign_expr()?;
            self.combine(height)?;
            return Ok(RawExpr::Ternary(Box::new(cond), Box::new(a), Box::new(b)));
        }
        Ok(cond)
    }

    fn parse_binary(&mut self, level: u8) -> Result<RawExpr, String> {
        const LEVELS: [&[(&str, BinOp)]; 11] = [
            &[("||", BinOp::Or)],
            &[("^^", BinOp::Xor)],
            &[("&&", BinOp::And)],
            &[("|", BinOp::BitOr)],
            &[("^", BinOp::BitXor)],
            &[("&", BinOp::BitAnd)],
            &[("==", BinOp::Equal), ("!=", BinOp::NotEqual)],
            &[
                ("<", BinOp::Less),
                (">", BinOp::Greater),
                ("<=", BinOp::LessEq),
                (">=", BinOp::GreaterEq),
            ],
            &[("<<", BinOp::Shl), (">>", BinOp::Shr)],
            &[("+", BinOp::Add), ("-", BinOp::Sub)],
            &[("*", BinOp::Mul), ("/", BinOp::Div), ("%", BinOp::Mod)],
        ];
        if level as usize >= LEVELS.len() {
            return self.parse_unary();
        }
        let mut lhs = self.parse_binary(level + 1)?;
        loop {
            let mut matched = None;
            for (sym, op) in LEVELS[level as usize] {
                if self.at_sym(sym) {
                    matched = Some(*op);
                    break;
                }
            }
            let Some(op) = matched else { break };
            self.next();
            let height = self.height;
            let rhs = self.parse_binary(level + 1)?;
            self.combine(height)?;
            lhs = RawExpr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<RawExpr, String> {
        type Make = fn(Box<RawExpr>) -> RawExpr;
        let make: Option<Make> = match self.peek() {
            Tok::Sym("+") => None,
            Tok::Sym("-") => Some(|e| RawExpr::Unary(UnOp::Neg, e)),
            Tok::Sym("!") => Some(|e| RawExpr::Unary(UnOp::Not, e)),
            Tok::Sym("~") => Some(|e| RawExpr::Unary(UnOp::BitNot, e)),
            Tok::Sym("++") => Some(|e| RawExpr::Incr(true, e, true)),
            Tok::Sym("--") => Some(|e| RawExpr::Incr(false, e, true)),
            _ => return self.parse_postfix(),
        };
        self.next();
        let e = self.nested(Self::parse_unary)?;
        self.combine(0)?;
        Ok(match make {
            Some(make) => make(Box::new(e)),
            None => e,
        })
    }

    fn parse_postfix(&mut self) -> Result<RawExpr, String> {
        let mut e = self.parse_primary()?;
        loop {
            if self.eat_sym("[") {
                let height = self.height;
                let idx = self.parse_expr()?;
                self.combine(height)?;
                self.expect_sym("]")?;
                e = RawExpr::Index(Box::new(e), Box::new(idx));
            } else if self.eat_sym(".") {
                let field = self.ident()?;
                self.combine(0)?;
                if field == "length" && self.at_sym("(") {
                    self.next();
                    self.expect_sym(")")?;
                    e = RawExpr::Length(Box::new(e));
                } else {
                    e = RawExpr::Field(Box::new(e), field);
                }
            } else if self.eat_sym("++") {
                self.combine(0)?;
                e = RawExpr::Incr(true, Box::new(e), false);
            } else if self.eat_sym("--") {
                self.combine(0)?;
                e = RawExpr::Incr(false, Box::new(e), false);
            } else {
                break;
            }
        }
        Ok(e)
    }

    fn parse_call_args(&mut self) -> Result<Vec<RawExpr>, String> {
        let mut args = Vec::new();
        let mut height = 0;
        if !self.eat_sym(")") {
            loop {
                args.push(self.parse_assign_expr()?);
                height = height.max(self.height);
                if self.eat_sym(",") {
                    continue;
                }
                self.expect_sym(")")?;
                break;
            }
        }
        self.height = height;
        self.combine(0)?;
        Ok(args)
    }

    fn parse_primary(&mut self) -> Result<RawExpr, String> {
        self.height = 0;
        match self.next() {
            Tok::Float(v) => Ok(RawExpr::Float(v)),
            Tok::Int(v) => Ok(RawExpr::Int(v)),
            Tok::UInt(v) => Ok(RawExpr::UInt(v)),
            Tok::Ident(name) => {
                if name == "true" {
                    return Ok(RawExpr::Bool(true));
                }
                if name == "false" {
                    return Ok(RawExpr::Bool(false));
                }
                if self.at_sym("[") && self.is_type_name(&name) {
                    // Array constructor `T[n](…)`.
                    let elem = Base::from_name(&name)
                        .map(Ty::new)
                        .or_else(|| self.struct_types.get(&name).copied())
                        .ok_or_else(|| format!("unknown type '{name}'"))?;
                    let mut ty = elem;
                    self.array_suffix(&mut ty)?;
                    self.expect_sym("(")?;
                    let args = self.parse_call_args()?;
                    return Ok(RawExpr::ArrayCtor(elem, ty.array, args));
                }
                if self.eat_sym("(") {
                    let args = self.parse_call_args()?;
                    return Ok(RawExpr::Call(name, args));
                }
                Ok(RawExpr::Name(name))
            }
            Tok::Sym("(") => {
                let e = self.parse_expr()?;
                self.expect_sym(")")?;
                Ok(e)
            }
            t => Err(format!("unexpected token {t:?}")),
        }
    }
}

// --- constant evaluation ----------------------------------------------------

struct ConstVal {
    ty: Ty,
    /// Slots as in the shader.
    data: Vec<f32>,
}

impl ConstVal {
    /// Turn every component into `scalar`.
    fn convert(&mut self, scalar: Base) {
        if self.ty.base.scalar() == scalar {
            return;
        }
        if let Some(code) = conversion(self.ty.base.scalar(), scalar) {
            for d in &mut self.data {
                *d = code.eval([*d, 0.0, 0.0, 0.0]);
            }
        }
        if let Some(base) = self.ty.base.with_scalar(scalar) {
            self.ty.base = base;
        }
    }
}

fn const_eval(
    expr: &RawExpr,
    consts: &HashMap<String, (u32, Ty)>,
    values: &[f32],
) -> Result<ConstVal, String> {
    let scalar = |base: Base, v: f32| ConstVal {
        ty: Ty::new(base),
        data: vec![v],
    };
    match expr {
        RawExpr::Float(v) => Ok(scalar(Base::Float, *v)),
        RawExpr::Int(v) => Ok(scalar(Base::Int, from_i32(*v))),
        RawExpr::UInt(v) => Ok(scalar(Base::UInt, f32::from_bits(*v))),
        RawExpr::Bool(v) => Ok(scalar(Base::Bool, if *v { 1.0 } else { 0.0 })),
        RawExpr::Name(name) => {
            let (off, ty) = consts
                .get(name)
                .copied()
                .ok_or_else(|| format!("'{name}' is not a constant"))?;
            let bits = ty.slots();
            let start = off as usize;
            let mut data = vec![0.0f32; bits];
            if start < values.len() {
                let end = (start + bits).min(values.len());
                data[..end - start].copy_from_slice(&values[start..end]);
            }
            Ok(ConstVal { ty, data })
        }
        RawExpr::Unary(op, inner) => {
            let mut v = const_eval(inner, consts, values)?;
            let code = unary_code(*op, v.ty.base.scalar());
            for d in &mut v.data {
                *d = code.eval([*d, 0.0, 0.0, 0.0]);
            }
            Ok(v)
        }
        RawExpr::Binary(op, a, b) => {
            let mut a = const_eval(a, consts, values)?;
            let mut b = const_eval(b, consts, values)?;
            if matches!(
                op,
                BinOp::Less
                    | BinOp::LessEq
                    | BinOp::Greater
                    | BinOp::GreaterEq
                    | BinOp::Equal
                    | BinOp::NotEqual
                    | BinOp::And
                    | BinOp::Or
                    | BinOp::Xor
            ) || [&a, &b]
                .iter()
                .any(|v| v.ty.base.is_matrix() || v.ty.is_array() || v.ty.base.is_bool())
            {
                return Err("unsupported constant expression".to_string());
            }
            if !(a.ty.base.is_integer() && b.ty.base.is_integer()) {
                a.convert(Base::Float);
                b.convert(Base::Float);
            }
            let (short, long) = (
                a.data.len().min(b.data.len()),
                a.data.len().max(b.data.len()),
            );
            if short != 1 && short != long {
                return Err("operand sizes do not match".to_string());
            }
            let (code, _) = binary_code(*op, a.ty.base.scalar());
            let at = |v: &ConstVal, i: usize| v.data[if v.data.len() == 1 { 0 } else { i }];
            let data = (0..long)
                .map(|i| code.eval([at(&a, i), at(&b, i), 0.0, 0.0]))
                .collect();
            let ty = if a.data.len() == long { a.ty } else { b.ty };
            Ok(ConstVal { ty, data })
        }
        RawExpr::Call(name, args) => {
            let Some(base) = Base::from_name(name) else {
                return Err(format!("unsupported constant function '{name}'"));
            };
            let ty = Ty::new(base);
            let mut data = Vec::new();
            for a in args {
                let mut v = const_eval(a, consts, values)?;
                if base.is_matrix() && v.ty.base.is_matrix() {
                    return Err("unsupported constant expression".to_string());
                }
                v.convert(base.scalar());
                // (Every argument can be a whole array.)
                if data.len() + v.data.len() > MAX_TYPE_SLOTS {
                    return Err("constructor has too many arguments".to_string());
                }
                data.extend_from_slice(&v.data);
            }
            let n = ty.slots();
            if base.is_matrix() && data.len() == 1 {
                let (cols, rows) = base.mat_dims();
                let d = data[0];
                data = vec![0.0; n];
                for c in 0..cols.min(rows) {
                    data[c * rows + c] = d;
                }
            } else if data.len() == 1 && n > 1 {
                data.resize(n, data[0]);
            } else {
                data.resize(n, 0.0);
            }
            Ok(ConstVal { ty, data })
        }
        RawExpr::ArrayCtor(elem, n, args) => {
            let mut data = Vec::new();
            for a in args {
                let mut v = const_eval(a, consts, values)?;
                v.convert(elem.base.scalar());
                if data.len() + v.data.len() > MAX_TYPE_SLOTS {
                    return Err("array constructor argument count mismatch".to_string());
                }
                data.extend_from_slice(&v.data);
            }
            let len = if *n == UNSIZED { args.len() as u32 } else { *n };
            check_size(elem.with_array(len), "array")?;
            if args.len() != len as usize {
                return Err("array constructor argument count mismatch".to_string());
            }
            data.resize(elem.slots() * len as usize, 0.0);
            Ok(ConstVal {
                ty: elem.with_array(len),
                data,
            })
        }
        _ => Err("unsupported constant initializer".to_string()),
    }
}

// --- compiler ---------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum GlobalKind {
    Uniform,
    Attribute,
    Varying,
    Const,
    /// A plain global variable (per-invocation storage).
    Private,
    /// A fragment shader output (per-invocation storage read back by the
    /// rasterizer).
    FragOut,
}

struct GlobalSym {
    kind: GlobalKind,
    ty: Ty,
    off: u32,
}

struct FnSig {
    name: String,
    /// Name, type and whether it is an `out`/`inout` parameter.
    params: Vec<(String, Ty, bool)>,
    ret: Ty,
    raw: Option<Vec<RawStmt>>,
}

struct Compiler {
    stage: Stage,
    version: u32,
    globals: HashMap<String, GlobalSym>,
    uniforms: Vec<VarDecl>,
    attributes: Vec<VarDecl>,
    varyings: Vec<VarDecl>,
    consts: Vec<f32>,
    const_syms: HashMap<String, (u32, Ty)>,
    uniform_slots: u32,
    varying_slots: u32,
    global_slots: u32,
    /// Initializers of plain globals, run by `main`'s prologue in order.
    global_inits: Vec<(RawExpr, Ty, u32)>,
    funcs: Vec<FnSig>,
    compiled: Vec<Option<Func>>,
    structs: Vec<StructLayout>,
    struct_names: HashMap<String, u16>,
    uniform_blocks: Vec<UniformBlock>,
    frag_outputs: Vec<(String, FragOutput)>,
    derivatives: bool,
    implicit_lod: bool,
    has_discard: bool,
    writes_frag_depth: bool,
    // per-function state
    scopes: Vec<Vec<(String, Ty, u32)>>,
    locals_next: u32,
    instrs: Vec<Instr>,
    loops: Vec<LoopCtx>,
    /// Condition and step of the current function's `for` loops.
    steps: Vec<(u32, u32)>,
    fn_ret: Ty,
    /// `out`/`inout` parameters of the current function (frame offset,
    /// type): pushed after the return value at every return.
    fn_outs: Vec<(u32, Ty)>,
}

struct StructLayout {
    name: String,
    ty: Ty,
    fields: Vec<(String, Ty, u32)>,
}

struct LoopCtx {
    breaks: Vec<usize>,
    continues: Vec<usize>,
    /// A `switch` (a `break` target only; `continue` goes to the loop).
    switch: bool,
}

pub fn compile(source: &str, stage: Stage) -> Result<Compiled, String> {
    let (pre, version) = preprocess(source)?;
    let toks = lex(&pre)?;
    let ast = Parser::new(toks).parse_shader()?;
    let mut c = Compiler::new(stage, version);
    c.compile_ast(ast)
}

fn align_up(v: u32, a: u32) -> u32 {
    v.div_ceil(a.max(1)) * a.max(1)
}

impl Compiler {
    fn new(stage: Stage, version: u32) -> Compiler {
        Compiler {
            stage,
            version,
            globals: HashMap::new(),
            uniforms: Vec::new(),
            attributes: Vec::new(),
            varyings: Vec::new(),
            consts: Vec::new(),
            const_syms: HashMap::new(),
            uniform_slots: 0,
            varying_slots: 0,
            global_slots: 0,
            global_inits: Vec::new(),
            funcs: Vec::new(),
            compiled: Vec::new(),
            structs: Vec::new(),
            struct_names: HashMap::new(),
            uniform_blocks: Vec::new(),
            frag_outputs: Vec::new(),
            derivatives: false,
            implicit_lod: false,
            has_discard: false,
            writes_frag_depth: false,
            scopes: Vec::new(),
            locals_next: 0,
            instrs: Vec::new(),
            loops: Vec::new(),
            steps: Vec::new(),
            fn_ret: Ty::new(Base::Void),
            fn_outs: Vec::new(),
        }
    }

    fn add_global(&mut self, name: &str, kind: GlobalKind, ty: Ty, off: u32) {
        self.globals
            .insert(name.to_string(), GlobalSym { kind, ty, off });
    }

    /// std140 base alignment and size of a type, in bytes.
    fn std140(&self, ty: Ty) -> (u32, u32) {
        if ty.is_array() {
            let (align, size) = self.std140(ty.elem());
            let stride = align_up(size, 16);
            return (align.max(16), stride * ty.array);
        }
        match ty.base {
            Base::Struct(_) => {
                let Some(layout) = self.structs.get(ty.struct_id as usize) else {
                    return (16, 0);
                };
                let mut cursor = 0;
                let mut align = 16;
                for (_, fty, _) in &layout.fields {
                    let (a, s) = self.std140(*fty);
                    cursor = align_up(cursor, a) + s;
                    align = align.max(a);
                }
                (align, align_up(cursor, align))
            }
            b if b.is_matrix() => {
                let (cols, _) = b.mat_dims();
                (16, 16 * cols as u32)
            }
            b => match b.components() {
                1 => (4, 4),
                2 => (8, 8),
                3 => (16, 12),
                _ => (16, 16),
            },
        }
    }

    /// Lay out one block member (recursively): uniform leaves read from the
    /// buffer and the active-uniform entries.
    fn block_layout(&self, ty: Ty, name: &str, byte: u32, slot: u32, block: &mut UniformBlock) {
        if ty.is_array() {
            let elem = ty.elem();
            let (align, size) = self.std140(elem);
            let stride = align_up(size, 16).max(align);
            if elem.is_struct() {
                for i in 0..ty.array {
                    self.block_layout(
                        elem,
                        &format!("{name}[{i}]"),
                        byte + i * stride,
                        slot + i * elem.slots() as u32,
                        block,
                    );
                }
                return;
            }
            let (cols, rows) = elem.base.mat_dims();
            block.members.push(BlockMember {
                name: format!("{name}[0]"),
                base: elem.base,
                size: ty.array,
                offset: byte,
                array_stride: stride,
                matrix_stride: if cols > 0 { 16 } else { 0 },
            });
            for i in 0..ty.array {
                self.block_leaves(
                    elem.base,
                    byte + i * stride,
                    slot + i * elem.slots() as u32,
                    block,
                );
            }
            let _ = rows;
            return;
        }
        if ty.is_struct() {
            let Some(layout) = self.structs.get(ty.struct_id as usize) else {
                return;
            };
            let mut cursor = byte;
            for (field, fty, foff) in &layout.fields {
                let (a, s) = self.std140(*fty);
                cursor = align_up(cursor, a);
                self.block_layout(*fty, &format!("{name}.{field}"), cursor, slot + foff, block);
                cursor += s;
            }
            return;
        }
        let cols = ty.base.mat_dims().0;
        block.members.push(BlockMember {
            name: name.to_string(),
            base: ty.base,
            size: 1,
            offset: byte,
            array_stride: 0,
            matrix_stride: if cols > 0 { 16 } else { 0 },
        });
        self.block_leaves(ty.base, byte, slot, block);
    }

    fn block_leaves(&self, base: Base, byte: u32, slot: u32, block: &mut UniformBlock) {
        let (cols, rows) = base.mat_dims();
        if cols > 0 {
            for c in 0..cols as u32 {
                block.leaves.push(BlockLeaf {
                    byte: byte + c * 16,
                    slot: slot + c * rows as u32,
                    comps: rows as u8,
                    scalar: Base::Float,
                });
            }
        } else {
            block.leaves.push(BlockLeaf {
                byte,
                slot,
                comps: base.components() as u8,
                scalar: base.scalar(),
            });
        }
    }

    fn compile_blocks(&mut self, blocks: &[RawBlock]) -> Result<(), String> {
        for raw in blocks {
            let index = self.uniform_blocks.len() as u32;
            // The block's members as a struct (its slot layout).
            let total: usize = raw.fields.iter().map(|f| f.1.slots()).sum();
            if total > MAX_TYPE_SLOTS || self.structs.len() >= usize::from(u16::MAX) {
                return Err(format!("uniform block '{}' is too large", raw.name));
            }
            self.check_storage()?;
            let id = self.structs.len() as u16;
            let mut fields = Vec::with_capacity(raw.fields.len());
            let mut slots = 0u32;
            for (name, ty) in &raw.fields {
                fields.push((name.clone(), *ty, slots));
                slots += ty.slots() as u32;
            }
            let struct_ty = Ty::structure(id, slots as u16);
            self.structs.push(StructLayout {
                name: raw.name.clone(),
                ty: struct_ty,
                fields: fields.clone(),
            });
            let base = self.uniform_slots;
            self.uniform_slots += slots;
            let mut block = UniformBlock {
                name: raw.name.clone(),
                size: 0,
                members: Vec::new(),
                leaves: Vec::new(),
            };
            let mut cursor = 0u32;
            for (fname, fty, foff) in &fields {
                let (a, s) = self.std140(*fty);
                cursor = align_up(cursor, a);
                let gl_name = match &raw.instance {
                    Some(_) => format!("{}.{fname}", raw.name),
                    None => fname.clone(),
                };
                self.block_layout(*fty, &gl_name, cursor, base + foff, &mut block);
                cursor += s;
            }
            block.size = align_up(cursor, 16);
            match &raw.instance {
                Some(inst) => {
                    let mut decl = VarDecl::new(inst, struct_ty, base);
                    decl.block = Some(index);
                    self.uniforms.push(decl);
                    self.add_global(inst, GlobalKind::Uniform, struct_ty, base);
                }
                None => {
                    for (fname, fty, foff) in &fields {
                        let mut decl = VarDecl::new(fname, *fty, base + foff);
                        decl.block = Some(index);
                        self.uniforms.push(decl);
                        self.add_global(fname, GlobalKind::Uniform, *fty, base + foff);
                    }
                }
            }
            self.uniform_blocks.push(block);
        }
        Ok(())
    }

    fn compile_ast(&mut self, ast: Ast) -> Result<Compiled, String> {
        for def in &ast.structs {
            let mut off = 0u32;
            let mut fields = Vec::with_capacity(def.fields.len());
            for (name, ty) in &def.fields {
                fields.push((name.clone(), *ty, off));
                off += ty.slots() as u32;
            }
            self.structs.push(StructLayout {
                name: def.name.clone(),
                ty: def.ty,
                fields,
            });
            self.struct_names.insert(def.name.clone(), def.ty.struct_id);
        }
        self.compile_blocks(&ast.blocks)?;
        let vertex = self.stage == Stage::Vertex;
        let outputs = ast
            .globals
            .iter()
            .filter(|g| g.qual == Qual::Out && !vertex)
            .count();
        if ast.funcs.len() > MAX_FUNCTIONS {
            return Err("too many functions".to_string());
        }
        for g in &ast.globals {
            check_size(g.ty, &g.name)?;
            self.check_storage()?;
            let qual = match (g.qual, vertex) {
                (Qual::In, true) => Qual::Attribute,
                (Qual::In, false) | (Qual::Out, true) => Qual::Varying,
                (q, _) => q,
            };
            match qual {
                Qual::Uniform => {
                    let off = self.uniform_slots;
                    self.uniform_slots += g.ty.slots() as u32;
                    self.uniforms.push(VarDecl::new(&g.name, g.ty, off));
                    self.add_global(&g.name, GlobalKind::Uniform, g.ty, off);
                }
                Qual::Attribute => {
                    if !vertex {
                        return Err("attribute in a fragment shader".to_string());
                    }
                    let off = self.attributes.len() as u32;
                    let mut decl = VarDecl::new(&g.name, g.ty, off);
                    decl.location = g.location;
                    self.attributes.push(decl);
                    self.add_global(&g.name, GlobalKind::Attribute, g.ty, off);
                }
                Qual::Varying => {
                    let off = self.varying_slots;
                    self.varying_slots += g.ty.slots() as u32;
                    let mut decl = VarDecl::new(&g.name, g.ty, off);
                    decl.flat = g.flat || g.ty.base.scalar() != Base::Float;
                    self.varyings.push(decl);
                    self.add_global(&g.name, GlobalKind::Varying, g.ty, off);
                }
                Qual::Out => {
                    // Fragment output.
                    let off = self.global_slots;
                    self.global_slots += g.ty.slots() as u32;
                    let location = match g.location {
                        Some(l) => l,
                        None if outputs == 1 => 0,
                        None => {
                            return Err(format!(
                                "output '{}' needs a layout location (several outputs)",
                                g.name
                            ));
                        }
                    };
                    if location as usize + g.ty.array.max(1) as usize > DRAW_BUFFERS {
                        return Err(format!("output '{}' has no draw buffer", g.name));
                    }
                    self.frag_outputs.push((
                        g.name.clone(),
                        FragOutput {
                            location,
                            off,
                            comps: g.ty.base.components().min(4) as u8,
                            scalar: g.ty.base.scalar(),
                            count: g.ty.array.max(1),
                        },
                    ));
                    self.add_global(&g.name, GlobalKind::FragOut, g.ty, off);
                }
                Qual::Const => {
                    let init = g
                        .init
                        .as_ref()
                        .ok_or_else(|| format!("const '{}' has no initializer", g.name))?;
                    let val = const_eval(init, &self.const_syms, &self.consts);
                    match val {
                        Ok(mut val) => {
                            val.convert(g.ty.base.scalar());
                            if val.ty.slots() != g.ty.slots() {
                                return Err(format!(
                                    "const '{}' initializer type mismatch",
                                    g.name
                                ));
                            }
                            let off = self.consts.len() as u32;
                            if self.consts.len() + g.ty.slots() > MAX_CONST_SLOTS {
                                return Err("constants are too large".to_string());
                            }
                            let mut data = val.data;
                            data.resize(g.ty.slots(), 0.0);
                            self.consts.extend_from_slice(&data);
                            self.const_syms.insert(g.name.clone(), (off, g.ty));
                            self.add_global(&g.name, GlobalKind::Const, g.ty, off);
                        }
                        Err(_) => {
                            // Initializers using built-in functions: computed
                            // per invocation like a plain global.
                            let off = self.global_slots;
                            self.global_slots += g.ty.slots() as u32;
                            self.global_inits.push((init.clone(), g.ty, off));
                            self.add_global(&g.name, GlobalKind::Private, g.ty, off);
                        }
                    }
                }
                Qual::None | Qual::In => {
                    let off = self.global_slots;
                    self.global_slots += g.ty.slots() as u32;
                    if let Some(init) = &g.init {
                        self.global_inits.push((init.clone(), g.ty, off));
                    }
                    self.add_global(&g.name, GlobalKind::Private, g.ty, off);
                }
            }
        }
        self.check_storage()?;
        for f in ast.funcs {
            self.funcs.push(FnSig {
                name: f.name,
                params: f.params.clone(),
                ret: f.ret,
                raw: f.body,
            });
        }
        self.compiled = (0..self.funcs.len()).map(|_| None).collect();
        for index in 0..self.funcs.len() {
            if self.funcs[index].raw.is_some() {
                let func = self.compile_function(index)?;
                self.compiled[index] = Some(func);
            }
        }
        let mut entry = None;
        for (i, sig) in self.funcs.iter().enumerate() {
            if sig.name == "main" && sig.params.is_empty() && self.compiled[i].is_some() {
                entry = Some(i);
                break;
            }
        }
        let entry = entry.ok_or_else(|| "missing main()".to_string())?;
        let mut funcs = Vec::with_capacity(self.funcs.len());
        for (i, slot) in self.compiled.iter_mut().enumerate() {
            match slot.take() {
                Some(func) => funcs.push(func),
                None => funcs.push(Func {
                    name: self.funcs[i].name.clone(),
                    params: self.funcs[i].params.iter().map(|p| p.1).collect(),
                    param_offsets: Vec::new(),
                    ret: self.funcs[i].ret,
                    instrs: vec![Instr::Return(None)],
                    locals: 0,
                    steps: Vec::new(),
                }),
            }
        }
        // GLSL has no recursion, and lane programs inline every call.
        super::lower::expanded_sizes(&funcs)?;
        let structs = self
            .structs
            .iter()
            .map(|s| StructDef {
                name: s.name.clone(),
                fields: s.fields.clone(),
            })
            .collect();
        Ok(Compiled {
            stage: self.stage,
            version: self.version,
            funcs,
            entry,
            uniforms: std::mem::take(&mut self.uniforms),
            attributes: std::mem::take(&mut self.attributes),
            varyings: std::mem::take(&mut self.varyings),
            consts: std::mem::take(&mut self.consts),
            structs,
            uniform_blocks: std::mem::take(&mut self.uniform_blocks),
            frag_outputs: std::mem::take(&mut self.frag_outputs),
            uniform_slots: self.uniform_slots,
            varying_slots: self.varying_slots,
            global_slots: self.global_slots,
            derivatives: self.derivatives,
            implicit_lod: self.implicit_lod,
            has_discard: self.has_discard,
            writes_frag_depth: self.writes_frag_depth,
        })
    }

    fn compile_function(&mut self, index: usize) -> Result<Func, String> {
        let name = self.funcs[index].name.clone();
        let params = self.funcs[index].params.clone();
        let ret = self.funcs[index].ret;
        let body = self.funcs[index].raw.clone().unwrap_or_default();
        self.scopes.clear();
        self.scopes.push(Vec::new());
        self.locals_next = 0;
        self.instrs.clear();
        self.loops.clear();
        self.fn_ret = ret;
        self.fn_outs.clear();
        let mut param_offsets = Vec::new();
        for (pname, pty, out) in &params {
            let off = self.alloc_local(*pty);
            self.scopes[0].push((pname.clone(), *pty, off));
            param_offsets.push(off);
            if *out {
                self.fn_outs.push((off, *pty));
            }
        }
        if name == "main" && params.is_empty() {
            for (init, ty, off) in std::mem::take(&mut self.global_inits) {
                let value_ty = self.compile_expr(&init)?;
                self.promote(value_ty, ty)?;
                self.emit(Instr::StoreGlobal { off, ty });
            }
        }
        for stmt in &body {
            self.compile_stmt(stmt)?;
        }
        if ret.base != Base::Void {
            for _ in 0..ret.slots() {
                self.emit(Instr::PushF(0.0));
            }
        }
        self.push_outs();
        self.instrs.push(Instr::Return(None));
        Ok(Func {
            name,
            params: params.iter().map(|p| p.1).collect(),
            param_offsets,
            ret,
            instrs: std::mem::take(&mut self.instrs),
            locals: self.locals_next,
            steps: std::mem::take(&mut self.steps),
        })
    }

    /// Push the current values of the `out` parameters (copied back by the
    /// caller).
    fn push_outs(&mut self) {
        for (off, ty) in self.fn_outs.clone() {
            self.emit(Instr::LoadLocal { off, ty });
        }
    }

    fn check_storage(&self) -> Result<(), String> {
        for (used, limit, what) in [
            (self.uniform_slots, MAX_UNIFORM_SLOTS, "uniforms"),
            (self.varying_slots, MAX_VARYING_SLOTS, "varyings"),
            (self.global_slots, MAX_GLOBAL_SLOTS, "global variables"),
        ] {
            if used > limit {
                return Err(format!("the {what} are too large"));
            }
        }
        Ok(())
    }

    /// Whether the function being compiled is still of a reasonable size.
    fn check_function(&self) -> Result<(), String> {
        if self.instrs.len() > MAX_INSTRUCTIONS || self.locals_next > MAX_LOCAL_SLOTS {
            return Err("function is too complex".to_string());
        }
        Ok(())
    }

    fn alloc_local(&mut self, ty: Ty) -> u32 {
        let off = self.locals_next;
        self.locals_next += ty.slots() as u32;
        off
    }

    fn lookup_local(&self, name: &str) -> Option<(Ty, u32)> {
        for scope in self.scopes.iter().rev() {
            for (n, ty, off) in scope.iter().rev() {
                if n == name {
                    return Some((*ty, *off));
                }
            }
        }
        None
    }

    fn declare_local(&mut self, name: &str, ty: Ty) -> Result<u32, String> {
        if let Some(scope) = self.scopes.last()
            && scope.iter().any(|(n, _, _)| n == name)
        {
            return Err(format!("redeclaration of '{name}'"));
        }
        let off = self.alloc_local(ty);
        if let Some(scope) = self.scopes.last_mut() {
            scope.push((name.to_string(), ty, off));
        }
        Ok(off)
    }

    fn here(&self) -> u32 {
        self.instrs.len() as u32
    }

    fn emit(&mut self, instr: Instr) -> usize {
        self.instrs.push(instr);
        self.instrs.len() - 1
    }

    fn patch(&mut self, at: usize, target: u32) {
        match self.instrs.get_mut(at) {
            Some(Instr::Jump(t)) | Some(Instr::JumpIfFalse(t)) | Some(Instr::JumpIfTrue(t)) => {
                *t = target
            }
            _ => {}
        }
    }

    fn check_boolish(&self, ty: Ty) -> Result<(), String> {
        if ty.base.is_bool() || matches!(ty.base, Base::Int | Base::UInt) {
            Ok(())
        } else {
            Err(format!("condition is not a boolean ({ty})"))
        }
    }

    fn compile_stmt(&mut self, stmt: &RawStmt) -> Result<(), String> {
        self.check_function()?;
        match stmt {
            RawStmt::Empty => Ok(()),
            RawStmt::Block(body) => {
                self.scopes.push(Vec::new());
                for s in body {
                    self.compile_stmt(s)?;
                }
                self.scopes.pop();
                Ok(())
            }
            RawStmt::Decl { ty, name, init } => {
                let mut ty = *ty;
                if ty.array == UNSIZED {
                    let Some(init) = init else {
                        return Err(format!("'{name}' has no array size"));
                    };
                    ty = self.infer_type(init)?;
                }
                check_size(ty, name)?;
                let ty = &ty;
                let off = self.declare_local(name, *ty)?;
                if let Some(init) = init {
                    let t = self.compile_expr(init)?;
                    self.promote(t, *ty)?;
                    self.emit(Instr::StoreLocal { off, ty: *ty });
                }
                Ok(())
            }
            RawStmt::Decls(list) => {
                for stmt in list {
                    self.compile_stmt(stmt)?;
                }
                Ok(())
            }
            RawStmt::Expr(e) => {
                let t = self.compile_expr(e)?;
                if t.slots() > 0 {
                    self.emit(Instr::Pop(t.slots() as u32));
                }
                Ok(())
            }
            RawStmt::If(cond, then, otherwise) => {
                let t = self.compile_expr(cond)?;
                self.check_boolish(t)?;
                let jf = self.emit(Instr::JumpIfFalse(0));
                self.compile_stmt(then)?;
                if let Some(other) = otherwise {
                    let jend = self.emit(Instr::Jump(0));
                    let else_at = self.here();
                    self.patch(jf, else_at);
                    self.compile_stmt(other)?;
                    let end = self.here();
                    self.patch(jend, end);
                } else {
                    let end = self.here();
                    self.patch(jf, end);
                }
                Ok(())
            }
            RawStmt::For(init, cond, step, body) => {
                self.scopes.push(Vec::new());
                if let Some(init) = init {
                    self.compile_stmt(init)?;
                }
                let cond_at = self.here();
                let mut cond_jump = None;
                if let Some(c) = cond {
                    let t = self.compile_expr(c)?;
                    self.check_boolish(t)?;
                    cond_jump = Some(self.emit(Instr::JumpIfFalse(0)));
                }
                self.loops.push(LoopCtx {
                    breaks: Vec::new(),
                    continues: Vec::new(),
                    switch: false,
                });
                self.compile_stmt(body)?;
                let step_at = self.here();
                self.steps.push((cond_at, step_at));
                if let Some(step) = step {
                    let t = self.compile_expr(step)?;
                    if t.slots() > 0 {
                        self.emit(Instr::Pop(t.slots() as u32));
                    }
                }
                self.emit(Instr::Jump(cond_at));
                let end = self.here();
                let ctx = self.loops.pop().unwrap();
                for b in ctx.breaks {
                    self.patch(b, end);
                }
                for c in ctx.continues {
                    self.patch(c, step_at);
                }
                if let Some(j) = cond_jump {
                    self.patch(j, end);
                }
                self.scopes.pop();
                Ok(())
            }
            RawStmt::While(cond, body) => {
                let cond_at = self.here();
                let t = self.compile_expr(cond)?;
                self.check_boolish(t)?;
                let jf = self.emit(Instr::JumpIfFalse(0));
                self.loops.push(LoopCtx {
                    breaks: Vec::new(),
                    continues: Vec::new(),
                    switch: false,
                });
                self.compile_stmt(body)?;
                self.emit(Instr::Jump(cond_at));
                let end = self.here();
                let ctx = self.loops.pop().unwrap();
                for b in ctx.breaks {
                    self.patch(b, end);
                }
                for c in ctx.continues {
                    self.patch(c, cond_at);
                }
                self.patch(jf, end);
                Ok(())
            }
            RawStmt::DoWhile(body, cond) => {
                let body_at = self.here();
                self.loops.push(LoopCtx {
                    breaks: Vec::new(),
                    continues: Vec::new(),
                    switch: false,
                });
                self.compile_stmt(body)?;
                let cond_at = self.here();
                let t = self.compile_expr(cond)?;
                self.check_boolish(t)?;
                self.emit(Instr::JumpIfTrue(body_at));
                let end = self.here();
                let ctx = self.loops.pop().unwrap();
                for b in ctx.breaks {
                    self.patch(b, end);
                }
                for c in ctx.continues {
                    self.patch(c, cond_at);
                }
                Ok(())
            }
            RawStmt::Return(value) => {
                if self.fn_ret.base == Base::Void {
                    if value.is_some() {
                        return Err("return value in a void function".to_string());
                    }
                    self.push_outs();
                    self.emit(Instr::Return(None));
                } else {
                    let expr = value
                        .as_ref()
                        .ok_or_else(|| "missing return value".to_string())?;
                    let t = self.compile_expr(expr)?;
                    self.promote(t, self.fn_ret)?;
                    self.push_outs();
                    self.emit(Instr::Return(Some(self.fn_ret)));
                }
                Ok(())
            }
            RawStmt::Break => {
                let Some(ctx) = self.loops.last_mut() else {
                    return Err("break outside a loop".to_string());
                };
                let j = self.instrs.len();
                ctx.breaks.push(j);
                self.instrs.push(Instr::Jump(0));
                Ok(())
            }
            RawStmt::Switch(selector, items) => self.compile_switch(selector, items),
            RawStmt::Continue => {
                let Some(ctx) = self.loops.iter_mut().rev().find(|l| !l.switch) else {
                    return Err("continue outside a loop".to_string());
                };
                let j = self.instrs.len();
                ctx.continues.push(j);
                self.instrs.push(Instr::Jump(0));
                Ok(())
            }
            RawStmt::Discard => {
                if self.stage != Stage::Fragment {
                    return Err("discard in a vertex shader".to_string());
                }
                self.has_discard = true;
                self.emit(Instr::Discard);
                Ok(())
            }
        }
    }

    /// `switch`: the selector goes to a temporary, each `case` compares it
    /// and jumps into the body (falling through like C); `break` leaves.
    fn compile_switch(&mut self, selector: &RawExpr, items: &[SwitchItem]) -> Result<(), String> {
        let sel_ty = self.compile_expr(selector)?;
        if !matches!(sel_ty.base, Base::Int | Base::UInt) {
            return Err("switch selector is not an integer".to_string());
        }
        self.scopes.push(Vec::new());
        let tmp = self.alloc_local(sel_ty);
        self.emit(Instr::StoreLocal {
            off: tmp,
            ty: sel_ty,
        });
        // Dispatch: compare against each case label in order.
        let mut case_jumps = Vec::new();
        let mut default_index = None;
        for (i, item) in items.iter().enumerate() {
            match item {
                SwitchItem::Case(Some(value)) => {
                    self.emit(Instr::LoadLocal {
                        off: tmp,
                        ty: sel_ty,
                    });
                    let vt = self.compile_expr(value)?;
                    if !matches!(vt.base, Base::Int | Base::UInt) {
                        return Err("case label is not an integer".to_string());
                    }
                    self.emit(Instr::Bin {
                        op: BinOp::Equal,
                        lhs: sel_ty,
                        rhs: sel_ty,
                        out: Ty::new(Base::Bool),
                    });
                    case_jumps.push((i, self.emit(Instr::JumpIfTrue(0))));
                }
                SwitchItem::Case(None) => default_index = Some(i),
                SwitchItem::Stmt(_) => {}
            }
        }
        let to_default = self.emit(Instr::Jump(0));
        self.loops.push(LoopCtx {
            breaks: Vec::new(),
            continues: Vec::new(),
            switch: true,
        });
        let mut targets = vec![0u32; items.len()];
        for (i, item) in items.iter().enumerate() {
            targets[i] = self.here();
            if let SwitchItem::Stmt(stmt) = item {
                self.compile_stmt(stmt)?;
            }
        }
        let end = self.here();
        let ctx = self.loops.pop().unwrap();
        for (i, at) in case_jumps {
            self.patch(at, targets[i]);
        }
        self.patch(to_default, default_index.map_or(end, |i| targets[i]));
        for b in ctx.breaks {
            self.patch(b, end);
        }
        // `continue` inside the switch belongs to the enclosing loop.
        if !ctx.continues.is_empty() {
            match self.loops.iter_mut().rev().find(|l| !l.switch) {
                Some(outer) => outer.continues.extend(ctx.continues),
                None => return Err("continue outside a loop".to_string()),
            }
        }
        self.scopes.pop();
        Ok(())
    }

    fn load_name(&mut self, name: &str) -> Result<Ty, String> {
        if let Some((ty, off)) = self.lookup_local(name) {
            self.emit(Instr::LoadLocal { off, ty });
            return Ok(ty);
        }
        if let Some(sym) = self.globals.get(name) {
            let (kind, ty, off) = (sym.kind, sym.ty, sym.off);
            match kind {
                GlobalKind::Uniform => {
                    self.emit(Instr::LoadUniform { slot: off, ty });
                }
                GlobalKind::Attribute => {
                    if self.stage != Stage::Vertex {
                        return Err(format!("attribute '{name}' in a fragment shader"));
                    }
                    self.emit(Instr::LoadAttrib { index: off, ty });
                }
                GlobalKind::Varying => {
                    self.emit(Instr::LoadVarying { off, ty });
                }
                GlobalKind::Const => {
                    self.emit(Instr::LoadConst { off, ty });
                }
                GlobalKind::Private | GlobalKind::FragOut => {
                    self.emit(Instr::LoadGlobal { off, ty });
                }
            }
            return Ok(ty);
        }
        if let Some((b, ty)) = builtin_var(name, self.stage) {
            self.emit(Instr::LoadBuiltin(b));
            return Ok(ty);
        }
        Err(format!("undeclared identifier '{name}'"))
    }

    fn infer_type(&self, expr: &RawExpr) -> Result<Ty, String> {
        match expr {
            RawExpr::Float(_) => Ok(Ty::new(Base::Float)),
            RawExpr::Int(_) => Ok(Ty::new(Base::Int)),
            RawExpr::UInt(_) => Ok(Ty::new(Base::UInt)),
            RawExpr::Bool(_) => Ok(Ty::new(Base::Bool)),
            RawExpr::Length(_) => Ok(Ty::new(Base::Int)),
            RawExpr::ArrayCtor(elem, n, args) => {
                let len = if *n == UNSIZED { args.len() as u32 } else { *n };
                Ok(elem.with_array(len))
            }
            RawExpr::Name(name) => {
                if let Some((ty, _)) = self.lookup_local(name) {
                    return Ok(ty);
                }
                if let Some(sym) = self.globals.get(name) {
                    return Ok(sym.ty);
                }
                if let Some((_, ty)) = builtin_var(name, self.stage) {
                    return Ok(ty);
                }
                Err(format!("undeclared identifier '{name}'"))
            }
            RawExpr::Unary(op, inner) => {
                let t = self.infer_type(inner)?;
                match op {
                    UnOp::Neg => {
                        if t.base.is_float() || t.base.is_integer() || t.base.is_matrix() {
                            Ok(t)
                        } else {
                            Err("invalid operand to unary '-'".to_string())
                        }
                    }
                    UnOp::Not => {
                        if t.base.is_bool() {
                            Ok(t)
                        } else {
                            Err("invalid operand to '!'".to_string())
                        }
                    }
                    UnOp::BitNot => {
                        if t.base.is_integer() {
                            Ok(t)
                        } else {
                            Err("invalid operand to '~'".to_string())
                        }
                    }
                }
            }
            RawExpr::Binary(op, a, b) => {
                let ta = self.infer_type(a)?;
                let tb = self.infer_type(b)?;
                binary_types(*op, ta, tb).map(|(_, _, out)| out)
            }
            RawExpr::Assign(_, lhs, _) => self.infer_type(lhs),
            RawExpr::Ternary(_, a, b) => {
                let ta = self.infer_type(a)?;
                let tb = self.infer_type(b)?;
                unify(ta, tb).ok_or_else(|| format!("incompatible ternary branches {ta} and {tb}"))
            }
            RawExpr::Call(name, args) => {
                if let Some(base) = Base::from_name(name) {
                    if base == Base::Void {
                        return Err("void constructor".to_string());
                    }
                    return Ok(Ty::new(base));
                }
                if let Some(ty) = self.struct_named(name) {
                    return Ok(ty);
                }
                let arg_types: Vec<Ty> = args
                    .iter()
                    .map(|a| self.infer_type(a))
                    .collect::<Result<_, _>>()?;
                if let Some((_, _, ret)) = self.select_user_fn(name, &arg_types) {
                    return Ok(ret);
                }
                if name == "modf" && arg_types.len() == 2 {
                    return Ok(float_want(arg_types[0]));
                }
                if let Some((_, ret, _)) = resolve_builtin(name, &arg_types) {
                    return Ok(ret);
                }
                Err(format!("unknown function '{name}'"))
            }
            RawExpr::Field(base, field) => {
                let t = self.infer_type(base)?;
                if t.base.is_struct() {
                    return self.struct_field(t, field).map(|(_, ty)| ty);
                }
                let (_, len) = swizzle_mask(field, t.base.components())?;
                let scalar = t.base.scalar();
                vector_of(scalar, len)
                    .map(Ty::new)
                    .ok_or_else(|| format!("invalid swizzle '.{field}'"))
            }
            RawExpr::Index(base, _) => {
                let t = self.infer_type(base)?;
                index_type(t)
            }
            RawExpr::Incr(_, inner, _) => self.infer_type(inner),
            RawExpr::Comma(_, b) => self.infer_type(b),
        }
    }

    fn struct_named(&self, name: &str) -> Option<Ty> {
        let id = *self.struct_names.get(name)?;
        self.structs.get(id as usize).map(|s| s.ty)
    }

    fn struct_field(&self, ty: Ty, field: &str) -> Result<(u32, Ty), String> {
        let layout = self
            .structs
            .get(ty.struct_id as usize)
            .ok_or_else(|| "unknown struct type".to_string())?;
        layout
            .fields
            .iter()
            .find(|(name, _, _)| name == field)
            .map(|(_, ty, off)| (*off, *ty))
            .ok_or_else(|| format!("struct has no field '{field}'"))
    }

    fn select_user_fn(&self, name: &str, args: &[Ty]) -> Option<(u32, Vec<Ty>, Ty)> {
        let mut fallback = None;
        for (i, sig) in self.funcs.iter().enumerate() {
            if sig.name != name || sig.params.len() != args.len() {
                continue;
            }
            if sig
                .params
                .iter()
                .zip(args)
                .all(|((_, want, _), got)| promotable(*got, *want))
            {
                let found = (i as u32, sig.params.iter().map(|p| p.1).collect(), sig.ret);
                if sig.raw.is_some() {
                    return Some(found);
                }
                fallback = Some(found);
            }
        }
        fallback
    }

    fn compile_expr(&mut self, expr: &RawExpr) -> Result<Ty, String> {
        self.check_function()?;
        match expr {
            RawExpr::Float(v) => {
                self.emit(Instr::PushF(*v));
                Ok(Ty::new(Base::Float))
            }
            RawExpr::Int(v) => {
                self.emit(Instr::PushI(*v));
                Ok(Ty::new(Base::Int))
            }
            RawExpr::UInt(v) => {
                self.emit(Instr::PushI(*v as i32));
                Ok(Ty::new(Base::UInt))
            }
            RawExpr::Bool(v) => {
                self.emit(Instr::PushB(*v));
                Ok(Ty::new(Base::Bool))
            }
            RawExpr::Length(inner) => {
                let t = self.infer_type(inner)?;
                let len = if t.is_array() {
                    t.array
                } else if t.base.is_matrix() {
                    t.base.mat_dims().0 as u32
                } else if t.base.is_vector() {
                    t.base.components() as u32
                } else {
                    return Err("length() of a non-array".to_string());
                };
                self.emit(Instr::PushI(len as i32));
                Ok(Ty::new(Base::Int))
            }
            RawExpr::ArrayCtor(elem, n, args) => {
                let len = if *n == UNSIZED { args.len() as u32 } else { *n };
                if args.len() != len as usize {
                    return Err("array constructor argument count mismatch".to_string());
                }
                let mut types = Vec::with_capacity(args.len());
                for arg in args {
                    let t = self.compile_expr(arg)?;
                    self.promote(t, *elem)?;
                    types.push(*elem);
                }
                let ty = elem.with_array(len);
                self.emit(Instr::Construct { ty, args: types });
                Ok(ty)
            }
            RawExpr::Name(name) => self.load_name(name),
            RawExpr::Unary(op, inner) => {
                let t = self.compile_expr(inner)?;
                let out = match op {
                    UnOp::Neg => {
                        if !(t.base.is_float() || t.base.is_integer() || t.base.is_matrix()) {
                            return Err("invalid operand to unary '-'".to_string());
                        }
                        t
                    }
                    UnOp::Not => {
                        if !t.base.is_bool() {
                            return Err("invalid operand to '!'".to_string());
                        }
                        t
                    }
                    UnOp::BitNot => {
                        if !t.base.is_integer() {
                            return Err("invalid operand to '~'".to_string());
                        }
                        t
                    }
                };
                self.emit(Instr::Un {
                    op: *op,
                    ty: t,
                    out,
                });
                Ok(out)
            }
            RawExpr::Binary(op, a, b) => {
                let ta = self.infer_type(a)?;
                let tb = self.infer_type(b)?;
                let (la, lb, out) = binary_types(*op, ta, tb)?;
                let actual_a = self.compile_expr(a)?;
                self.promote(actual_a, la)?;
                let actual_b = self.compile_expr(b)?;
                self.promote(actual_b, lb)?;
                self.emit(Instr::Bin {
                    op: *op,
                    lhs: la,
                    rhs: lb,
                    out,
                });
                Ok(out)
            }
            RawExpr::Assign(op, lhs, rhs) => self.compile_assign(op, lhs, rhs),
            RawExpr::Ternary(cond, a, b) => {
                let ct = self.compile_expr(cond)?;
                self.check_boolish(ct)?;
                let ta = self.infer_type(a)?;
                let tb = self.infer_type(b)?;
                let out = unify(ta, tb)
                    .ok_or_else(|| format!("incompatible ternary branches {ta} and {tb}"))?;
                let jf = self.emit(Instr::JumpIfFalse(0));
                let actual_a = self.compile_expr(a)?;
                self.promote(actual_a, out)?;
                let jend = self.emit(Instr::Jump(0));
                let else_at = self.here();
                self.patch(jf, else_at);
                let actual_b = self.compile_expr(b)?;
                self.promote(actual_b, out)?;
                let end = self.here();
                self.patch(jend, end);
                Ok(out)
            }
            RawExpr::Call(name, args) => {
                if let Some(base) = Base::from_name(name) {
                    if base == Base::Void {
                        return Err("void constructor".to_string());
                    }
                    return self.compile_construct(base, args);
                }
                if let Some(ty) = self.struct_named(name) {
                    return self.compile_struct_construct(ty, args);
                }
                let arg_types: Vec<Ty> = args
                    .iter()
                    .map(|a| self.infer_type(a))
                    .collect::<Result<_, _>>()?;
                if let Some((func, params, ret)) = self.select_user_fn(name, &arg_types) {
                    for (arg, want) in args.iter().zip(params.iter()) {
                        let t = self.compile_expr(arg)?;
                        self.promote(t, *want)?;
                    }
                    let outs: Vec<(usize, Ty)> = self.funcs[func as usize]
                        .params
                        .iter()
                        .enumerate()
                        .filter(|(_, p)| p.2)
                        .map(|(i, p)| (i, p.1))
                        .collect();
                    self.emit(Instr::CallUser { func, params, ret });
                    if !outs.is_empty() {
                        // Stack: [ret][out values…]; park them, then store each
                        // into its argument lvalue.
                        let mut temps = Vec::with_capacity(outs.len());
                        for (_, ty) in outs.iter().rev() {
                            let tmp = self.alloc_local(*ty);
                            self.emit(Instr::StoreLocal { off: tmp, ty: *ty });
                            temps.push(tmp);
                        }
                        temps.reverse();
                        for ((i, ty), tmp) in outs.iter().zip(temps) {
                            let lv = self.resolve_lvalue(&args[*i])?;
                            let lty = lvalue_type(&lv);
                            self.begin_store(&lv)?;
                            self.emit(Instr::LoadLocal { off: tmp, ty: *ty });
                            self.promote(*ty, lty).or_else(|_| {
                                if lty == *ty {
                                    Ok(())
                                } else {
                                    Err(format!("out argument type mismatch ({ty} vs {lty})"))
                                }
                            })?;
                            self.finish_store(&lv)?;
                        }
                    }
                    return Ok(ret);
                }
                if name == "modf" && args.len() == 2 {
                    return self.compile_modf(&args[0], &args[1]);
                }
                if let Some((f, ret, expected)) = resolve_builtin(name, &arg_types) {
                    match f {
                        BuiltinFn::DFdx | BuiltinFn::DFdy | BuiltinFn::Fwidth => {
                            if self.stage != Stage::Fragment {
                                return Err(format!("'{name}' is fragment-only"));
                            }
                            self.derivatives = true;
                        }
                        BuiltinFn::Tex(call) if call.op == TexOp::Implicit => {
                            self.implicit_lod |= self.stage == Stage::Fragment;
                        }
                        _ => {}
                    }
                    for (arg, want) in args.iter().zip(expected.iter()) {
                        let t = self.compile_expr(arg)?;
                        self.promote(t, *want)?;
                    }
                    self.emit(Instr::CallBuiltin {
                        f,
                        ret,
                        args: expected,
                    });
                    return Ok(ret);
                }
                Err(format!("unknown function '{name}'"))
            }
            RawExpr::Field(base, field) => {
                let base_ty = self.infer_type(base)?;
                if base_ty.base.is_struct() {
                    if let Some(place) = self.direct_place(expr) {
                        return Ok(self.load_place(place));
                    }
                    let (off, ty) = self.struct_field(base_ty, field)?;
                    self.compile_expr(base)?;
                    self.emit(Instr::Extract {
                        off,
                        total: base_ty.slots() as u32,
                        ty,
                    });
                    return Ok(ty);
                }
                let src = self.compile_expr(base)?;
                if !src.base.is_vector() {
                    return Err(format!("swizzle on non-vector type {src}"));
                }
                let (mask, len) = swizzle_mask(field, src.base.components())?;
                let out = Ty::new(
                    vector_of(src.base.scalar(), len)
                        .ok_or_else(|| "invalid swizzle".to_string())?,
                );
                self.emit(Instr::Swizzle { src, out, mask });
                Ok(out)
            }
            RawExpr::Index(base, index) => {
                if let Some(place) = self.direct_place(expr) {
                    return Ok(self.load_place(place));
                }
                if let RawExpr::Name(name) = &**base
                    && name == "gl_FragData"
                {
                    let _ = self.compile_expr(index)?;
                    self.emit(Instr::Pop(1));
                    self.emit(Instr::LoadBuiltin(Builtin::FragData0));
                    return Ok(Ty::new(Base::Vec4));
                }
                let src = self.compile_expr(base)?;
                let it = self.compile_expr(index)?;
                if !matches!(it.base, Base::Int | Base::UInt) {
                    return Err("index is not an integer".to_string());
                }
                let out = index_type(src)?;
                self.emit(Instr::Index { src, out });
                Ok(out)
            }
            RawExpr::Incr(inc, inner, _prefix) => {
                let one = if self.infer_type(inner)?.base.scalar() == Base::UInt {
                    RawExpr::UInt(1)
                } else {
                    RawExpr::Int(1)
                };
                let op = if *inc { BinOp::Add } else { BinOp::Sub };
                self.compile_assign(&Some(op), inner, &one)
            }
            RawExpr::Comma(a, b) => {
                let ta = self.compile_expr(a)?;
                if ta.slots() > 0 {
                    self.emit(Instr::Pop(ta.slots() as u32));
                }
                self.compile_expr(b)
            }
        }
    }

    /// Storage of a variable, struct field chain or constant array index
    /// (`lights[0].color`): loaded directly instead of loading the whole
    /// aggregate and extracting.
    fn direct_place(&self, expr: &RawExpr) -> Option<(Option<GlobalKind>, u32, Ty)> {
        match expr {
            RawExpr::Name(name) => {
                if let Some((ty, off)) = self.lookup_local(name) {
                    return Some((None, off, ty));
                }
                let sym = self.globals.get(name)?;
                (sym.kind != GlobalKind::Attribute).then_some((Some(sym.kind), sym.off, sym.ty))
            }
            RawExpr::Field(base, field) => {
                let (kind, off, ty) = self.direct_place(base)?;
                if !ty.is_struct() || ty.is_array() {
                    return None;
                }
                let (foff, fty) = self.struct_field(ty, field).ok()?;
                Some((kind, off + foff, fty))
            }
            RawExpr::Index(base, index) => {
                let RawExpr::Int(i) = **index else {
                    return None;
                };
                let (kind, off, ty) = self.direct_place(base)?;
                if !ty.is_array() || i < 0 || i as u32 >= ty.array {
                    return None;
                }
                let elem = ty.elem();
                Some((kind, off + i as u32 * elem.slots() as u32, elem))
            }
            _ => None,
        }
    }

    fn load_place(&mut self, (kind, off, ty): (Option<GlobalKind>, u32, Ty)) -> Ty {
        self.emit(match kind {
            None => Instr::LoadLocal { off, ty },
            Some(GlobalKind::Uniform) => Instr::LoadUniform { slot: off, ty },
            Some(GlobalKind::Varying) => Instr::LoadVarying { off, ty },
            Some(GlobalKind::Const) => Instr::LoadConst { off, ty },
            Some(_) => Instr::LoadGlobal { off, ty },
        });
        ty
    }

    /// `modf(x, out i)`: `i = trunc(x)`, returns `x - trunc(x)`.
    fn compile_modf(&mut self, x: &RawExpr, out: &RawExpr) -> Result<Ty, String> {
        let xt = self.infer_type(x)?;
        if !(xt.base.is_float() || xt.base.is_integer()) {
            return Err("modf needs a float argument".to_string());
        }
        let ty = float_want(xt);
        let actual = self.compile_expr(x)?;
        self.promote(actual, ty)?;
        let tmp = self.alloc_local(ty);
        self.emit(Instr::StoreLocal { off: tmp, ty });
        let lv = self.resolve_lvalue(out)?;
        if lvalue_type(&lv) != ty {
            return Err("modf out parameter type mismatch".to_string());
        }
        let trunc = Instr::CallBuiltin {
            f: BuiltinFn::Trunc,
            ret: ty,
            args: vec![ty],
        };
        self.begin_store(&lv)?;
        self.emit(Instr::LoadLocal { off: tmp, ty });
        self.emit(trunc.clone());
        self.finish_store(&lv)?;
        self.emit(Instr::LoadLocal { off: tmp, ty });
        self.emit(Instr::LoadLocal { off: tmp, ty });
        self.emit(trunc);
        self.emit(Instr::Bin {
            op: BinOp::Sub,
            lhs: ty,
            rhs: ty,
            out: ty,
        });
        Ok(ty)
    }

    fn compile_construct(&mut self, base: Base, args: &[RawExpr]) -> Result<Ty, String> {
        let ty = Ty::new(base);
        let inferred: Vec<Ty> = args
            .iter()
            .map(|a| self.infer_type(a))
            .collect::<Result<_, _>>()?;
        let total: usize = inferred.iter().map(|t| t.slots()).sum();
        if base.is_matrix() {
            let single =
                inferred.len() == 1 && (inferred[0].base.is_matrix() || inferred[0].slots() == 1);
            if !single && total < ty.slots() {
                return Err(format!("not enough components for {base:?} constructor"));
            }
        } else if base.is_vector() {
            let single = inferred.len() == 1 && inferred[0].slots() == 1;
            if !single && total < ty.slots() {
                return Err(format!("not enough components for {base:?} constructor"));
            }
        } else if base.is_sampler() {
            return Err("sampler constructors are not supported".to_string());
        } else if inferred.len() != 1 {
            return Err("scalar constructor needs one argument".to_string());
        }
        let mut types = Vec::with_capacity(args.len());
        for arg in args {
            types.push(self.compile_expr(arg)?);
        }
        self.emit(Instr::Construct { ty, args: types });
        Ok(ty)
    }

    fn compile_struct_construct(&mut self, ty: Ty, args: &[RawExpr]) -> Result<Ty, String> {
        let inferred: Vec<Ty> = args
            .iter()
            .map(|a| self.infer_type(a))
            .collect::<Result<_, _>>()?;
        let total: usize = inferred.iter().map(|t| t.slots()).sum();
        let copy = args.len() == 1 && inferred[0].base.is_struct();
        if !copy && total < ty.slots() {
            return Err("not enough components for struct constructor".to_string());
        }
        let fields: Vec<Ty> = self
            .structs
            .get(ty.struct_id as usize)
            .filter(|s| !copy && s.fields.len() == args.len())
            .map_or(Vec::new(), |s| s.fields.iter().map(|f| f.1).collect());
        let mut types = Vec::with_capacity(args.len());
        for (i, arg) in args.iter().enumerate() {
            let mut t = self.compile_expr(arg)?;
            if let Some(want) = fields.get(i)
                && promotable(t, *want)
            {
                self.promote(t, *want)?;
                t = *want;
            }
            types.push(t);
        }
        self.emit(Instr::Construct { ty, args: types });
        Ok(ty)
    }

    fn promote(&mut self, from: Ty, to: Ty) -> Result<(), String> {
        if from == to {
            return Ok(());
        }
        if promotable(from, to) {
            self.emit(Instr::Convert { from, to });
            Ok(())
        } else {
            Err(format!("cannot convert {from} to {to}"))
        }
    }

    fn compile_assign(
        &mut self,
        op: &Option<BinOp>,
        lhs: &RawExpr,
        rhs: &RawExpr,
    ) -> Result<Ty, String> {
        let lv = self.resolve_lvalue(lhs)?;
        let lty = lvalue_type(&lv);
        match op {
            None => {
                self.begin_store(&lv)?;
                let actual = self.compile_expr(rhs)?;
                self.promote(actual, lty)?;
                self.finish_store(&lv)?;
                self.load_lvalue(&lv)?;
                Ok(lty)
            }
            Some(op) => {
                let rty = self.infer_type(rhs)?;
                let (la, lb, out) = binary_types(*op, lty, rty)?;
                self.begin_store(&lv)?;
                self.load_lvalue(&lv)?;
                self.promote(lty, la)?;
                let actual = self.compile_expr(rhs)?;
                self.promote(actual, lb)?;
                self.emit(Instr::Bin {
                    op: *op,
                    lhs: la,
                    rhs: lb,
                    out,
                });
                self.promote(out, lty)?;
                self.finish_store(&lv)?;
                self.load_lvalue(&lv)?;
                Ok(lty)
            }
        }
    }

    /// Push the enclosing values (and indices) a composite lvalue's store
    /// rebuilds, outermost first, before the value is compiled.
    fn begin_store(&mut self, lv: &LValue) -> Result<(), String> {
        match lv {
            LValue::Swizzle { base, .. } | LValue::Field { base, .. } => {
                self.begin_store(base)?;
                self.load_lvalue(base)?;
                Ok(())
            }
            LValue::Index { base, index, .. } => {
                self.begin_store(base)?;
                self.load_lvalue(base)?;
                let it = self.compile_expr(index)?;
                if !matches!(it.base, Base::Int | Base::UInt) {
                    return Err("index is not an integer".to_string());
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Store the value on top of the stack into `lv` (consuming what
    /// `begin_store` pushed).
    fn finish_store(&mut self, lv: &LValue) -> Result<(), String> {
        match lv {
            LValue::Local { off, ty } => {
                self.emit(Instr::StoreLocal { off: *off, ty: *ty });
                Ok(())
            }
            LValue::Uniform { .. } => Err("uniforms are read-only".to_string()),
            LValue::Private { off, ty } => {
                self.emit(Instr::StoreGlobal { off: *off, ty: *ty });
                Ok(())
            }
            LValue::Varying { off, ty } => {
                if self.stage != Stage::Vertex {
                    return Err("varyings are read-only in a fragment shader".to_string());
                }
                self.emit(Instr::StoreVarying { off: *off, ty: *ty });
                Ok(())
            }
            LValue::Builtin(b, _) => {
                match b {
                    Builtin::Position | Builtin::PointSize => {
                        if self.stage != Stage::Vertex {
                            return Err("gl_Position is vertex-only".to_string());
                        }
                    }
                    Builtin::FragColor | Builtin::FragData0 => {
                        if self.stage != Stage::Fragment {
                            return Err("gl_FragColor is fragment-only".to_string());
                        }
                    }
                    Builtin::FragDepth => {
                        if self.stage != Stage::Fragment {
                            return Err("gl_FragDepth is fragment-only".to_string());
                        }
                        self.writes_frag_depth = true;
                    }
                    _ => return Err("built-in is read-only".to_string()),
                }
                self.emit(Instr::StoreBuiltin(*b));
                Ok(())
            }
            LValue::Swizzle {
                base,
                base_ty,
                out,
                mask,
            } => {
                self.emit(Instr::SwizzleSet {
                    base: *base_ty,
                    rhs: *out,
                    mask: *mask,
                });
                self.finish_store(base)
            }
            LValue::Field {
                base,
                base_ty,
                off,
                ty,
            } => {
                self.emit(Instr::Insert {
                    off: *off,
                    total: base_ty.slots() as u32,
                    val: *ty,
                });
                self.finish_store(base)
            }
            LValue::Index {
                base, base_ty, val, ..
            } => {
                self.emit(Instr::IndexSet {
                    base: *base_ty,
                    val: *val,
                });
                self.finish_store(base)
            }
        }
    }

    fn load_lvalue(&mut self, lv: &LValue) -> Result<Ty, String> {
        match lv {
            LValue::Local { off, ty } => {
                self.emit(Instr::LoadLocal { off: *off, ty: *ty });
                Ok(*ty)
            }
            LValue::Uniform { off, ty } => {
                self.emit(Instr::LoadUniform {
                    slot: *off,
                    ty: *ty,
                });
                Ok(*ty)
            }
            LValue::Private { off, ty } => {
                self.emit(Instr::LoadGlobal { off: *off, ty: *ty });
                Ok(*ty)
            }
            LValue::Varying { off, ty } => {
                self.emit(Instr::LoadVarying { off: *off, ty: *ty });
                Ok(*ty)
            }
            LValue::Builtin(b, ty) => {
                self.emit(Instr::LoadBuiltin(*b));
                Ok(*ty)
            }
            LValue::Swizzle {
                base,
                base_ty,
                out,
                mask,
            } => {
                self.load_lvalue(base)?;
                self.emit(Instr::Swizzle {
                    src: *base_ty,
                    out: *out,
                    mask: *mask,
                });
                Ok(*out)
            }
            LValue::Field {
                base,
                base_ty,
                off,
                ty,
            } => {
                self.load_lvalue(base)?;
                self.emit(Instr::Extract {
                    off: *off,
                    total: base_ty.slots() as u32,
                    ty: *ty,
                });
                Ok(*ty)
            }
            LValue::Index {
                base,
                index,
                base_ty,
                out,
                ..
            } => {
                self.load_lvalue(base)?;
                let it = self.compile_expr(index)?;
                if !matches!(it.base, Base::Int | Base::UInt) {
                    return Err("index is not an integer".to_string());
                }
                self.emit(Instr::Index {
                    src: *base_ty,
                    out: *out,
                });
                Ok(*out)
            }
        }
    }

    fn resolve_lvalue(&self, expr: &RawExpr) -> Result<LValue, String> {
        match expr {
            RawExpr::Name(name) => {
                if let Some((ty, off)) = self.lookup_local(name) {
                    return Ok(LValue::Local { off, ty });
                }
                if let Some(sym) = self.globals.get(name) {
                    return Ok(match sym.kind {
                        GlobalKind::Uniform => LValue::Uniform {
                            off: sym.off,
                            ty: sym.ty,
                        },
                        GlobalKind::Attribute => LValue::Uniform {
                            off: sym.off,
                            ty: sym.ty,
                        },
                        GlobalKind::Varying => LValue::Varying {
                            off: sym.off,
                            ty: sym.ty,
                        },
                        GlobalKind::Const => {
                            return Err(format!("'{name}' is read-only"));
                        }
                        GlobalKind::Private | GlobalKind::FragOut => LValue::Private {
                            off: sym.off,
                            ty: sym.ty,
                        },
                    });
                }
                if let Some((b, ty)) = builtin_var(name, self.stage) {
                    return Ok(LValue::Builtin(b, ty));
                }
                Err(format!("undeclared identifier '{name}'"))
            }
            RawExpr::Field(base, field) => {
                let b = self.resolve_lvalue(base)?;
                let bty = lvalue_type(&b);
                if bty.base.is_struct() {
                    let (off, ty) = self.struct_field(bty, field)?;
                    return Ok(LValue::Field {
                        base: Box::new(b),
                        base_ty: bty,
                        off,
                        ty,
                    });
                }
                if !bty.base.is_vector() {
                    return Err(format!("swizzle on non-vector type {bty}"));
                }
                let (mask, len) = swizzle_mask(field, bty.base.components())?;
                let out = Ty::new(
                    vector_of(bty.base.scalar(), len)
                        .ok_or_else(|| "invalid swizzle".to_string())?,
                );
                Ok(LValue::Swizzle {
                    base: Box::new(b),
                    base_ty: bty,
                    out,
                    mask,
                })
            }
            RawExpr::Index(base, index) => {
                if let RawExpr::Name(name) = &**base
                    && name == "gl_FragData"
                {
                    return Ok(LValue::Builtin(Builtin::FragData0, Ty::new(Base::Vec4)));
                }
                let b = self.resolve_lvalue(base)?;
                let bty = lvalue_type(&b);
                let out = index_type(bty)?;
                Ok(LValue::Index {
                    base: Box::new(b),
                    index: (**index).clone(),
                    base_ty: bty,
                    out,
                    val: out,
                })
            }
            _ => Err("expression is not assignable".to_string()),
        }
    }
}

enum LValue {
    Local {
        off: u32,
        ty: Ty,
    },
    Uniform {
        off: u32,
        ty: Ty,
    },
    Private {
        off: u32,
        ty: Ty,
    },
    Varying {
        off: u32,
        ty: Ty,
    },
    Builtin(Builtin, Ty),
    Swizzle {
        base: Box<LValue>,
        base_ty: Ty,
        out: Ty,
        mask: [u8; 4],
    },
    Field {
        base: Box<LValue>,
        base_ty: Ty,
        off: u32,
        ty: Ty,
    },
    Index {
        base: Box<LValue>,
        index: RawExpr,
        base_ty: Ty,
        out: Ty,
        val: Ty,
    },
}

fn lvalue_type(lv: &LValue) -> Ty {
    match lv {
        LValue::Local { ty, .. }
        | LValue::Uniform { ty, .. }
        | LValue::Private { ty, .. }
        | LValue::Varying { ty, .. }
        | LValue::Builtin(_, ty) => *ty,
        LValue::Swizzle { out, .. } => *out,
        LValue::Field { ty, .. } => *ty,
        LValue::Index { out, .. } => *out,
    }
}

fn builtin_var(name: &str, stage: Stage) -> Option<(Builtin, Ty)> {
    match name {
        "gl_Position" if stage == Stage::Vertex => Some((Builtin::Position, Ty::new(Base::Vec4))),
        "gl_PointSize" if stage == Stage::Vertex => {
            Some((Builtin::PointSize, Ty::new(Base::Float)))
        }
        "gl_FragCoord" if stage == Stage::Fragment => {
            Some((Builtin::FragCoord, Ty::new(Base::Vec4)))
        }
        "gl_FrontFacing" if stage == Stage::Fragment => {
            Some((Builtin::FrontFacing, Ty::new(Base::Bool)))
        }
        "gl_PointCoord" if stage == Stage::Fragment => {
            Some((Builtin::PointCoord, Ty::new(Base::Vec2)))
        }
        "gl_FragColor" if stage == Stage::Fragment => {
            Some((Builtin::FragColor, Ty::new(Base::Vec4)))
        }
        "gl_FragDepth" if stage == Stage::Fragment => {
            Some((Builtin::FragDepth, Ty::new(Base::Float)))
        }
        "gl_VertexID" if stage == Stage::Vertex => Some((Builtin::VertexID, Ty::new(Base::Int))),
        "gl_InstanceID" if stage == Stage::Vertex => {
            Some((Builtin::InstanceID, Ty::new(Base::Int)))
        }
        "gl_DrawID" if stage == Stage::Vertex => Some((Builtin::DrawID, Ty::new(Base::Int))),
        "gl_FragDepthEXT" if stage == Stage::Fragment => {
            Some((Builtin::FragDepth, Ty::new(Base::Float)))
        }
        _ => None,
    }
}

fn index_type(ty: Ty) -> Result<Ty, String> {
    if ty.is_array() {
        Ok(ty.elem())
    } else if ty.base.is_matrix() {
        Ok(Ty::new(
            vector_of(Base::Float, ty.base.mat_dims().1).unwrap_or(Base::Vec4),
        ))
    } else if ty.base.is_vector() {
        Ok(Ty::new(ty.base.scalar()))
    } else {
        Err(format!("cannot index type {ty}"))
    }
}

fn swizzle_mask(field: &str, components: usize) -> Result<([u8; 4], usize), String> {
    if field.is_empty() || field.len() > 4 {
        return Err(format!("invalid swizzle '.{field}'"));
    }
    let mut mask = [255u8; 4];
    for (i, c) in field.chars().enumerate() {
        let idx = match c {
            'x' | 'r' | 's' => 0,
            'y' | 'g' | 't' => 1,
            'z' | 'b' | 'p' => 2,
            'w' | 'a' | 'q' => 3,
            _ => return Err(format!("invalid swizzle '.{field}'")),
        };
        if idx >= components {
            return Err(format!("swizzle '.{field}' out of range"));
        }
        mask[i] = idx as u8;
    }
    Ok((mask, field.len()))
}

/// Implicit conversions accepted: int/uint → float (ES 1.00 is stricter
/// than browsers need; ES 3.00 shaders that compile in Chrome never rely on
/// more).
fn promotable(from: Ty, to: Ty) -> bool {
    from == to
        || (from.array == to.array
            && from.base.is_integer()
            && to.base.is_float()
            && to.base == from.base.to_float())
}

fn unify(a: Ty, b: Ty) -> Option<Ty> {
    if a == b {
        Some(a)
    } else if promotable(a, b) {
        Some(b)
    } else if promotable(b, a) {
        Some(a)
    } else {
        None
    }
}

fn is_floatish(base: Base) -> bool {
    base.is_float() || base.is_matrix()
}

fn binary_types(op: BinOp, lhs: Ty, rhs: Ty) -> Result<(Ty, Ty, Ty), String> {
    if matches!(op, BinOp::Equal | BinOp::NotEqual)
        && (lhs.is_array() || rhs.is_array() || lhs.is_struct() || rhs.is_struct())
    {
        if lhs != rhs {
            return Err(format!("comparison of {lhs} and {rhs}"));
        }
        return Ok((lhs, rhs, Ty::new(Base::Bool)));
    }
    if lhs.is_array() || rhs.is_array() {
        return Err("arrays have no operators".to_string());
    }
    if lhs.base.is_struct() || rhs.base.is_struct() {
        return Err("structs have no operators".to_string());
    }
    let mut l = lhs;
    let mut r = rhs;
    if is_floatish(l.base) && r.base.is_integer() {
        r.base = r.base.to_float();
    } else if is_floatish(r.base) && l.base.is_integer() {
        l.base = l.base.to_float();
    }
    let same_scalar = l.base.scalar() == r.base.scalar();
    let out = match op {
        BinOp::And | BinOp::Or | BinOp::Xor => {
            if !l.base.is_bool() || !r.base.is_bool() {
                return Err("logical operators need bool operands".to_string());
            }
            if l != r {
                return Err("logical operands have different types".to_string());
            }
            Ty::new(Base::Bool)
        }
        BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => {
            if !l.base.is_integer() || !r.base.is_integer() || !same_scalar {
                return Err("bitwise operators need matching integer operands".to_string());
            }
            if l == r || r.base.is_scalar() {
                l
            } else if l.base.is_scalar() {
                r
            } else {
                return Err("bitwise operand sizes differ".to_string());
            }
        }
        BinOp::Shl | BinOp::Shr => {
            if !l.base.is_integer() || !r.base.is_integer() {
                return Err("shift needs integer operands".to_string());
            }
            l
        }
        BinOp::Less | BinOp::LessEq | BinOp::Greater | BinOp::GreaterEq => {
            if l != r || !l.base.is_scalar() {
                return Err("comparison is scalar-only".to_string());
            }
            Ty::new(Base::Bool)
        }
        BinOp::Equal | BinOp::NotEqual => {
            if l != r {
                return Err(format!("comparison of {l} and {r}"));
            }
            Ty::new(Base::Bool)
        }
        BinOp::Add | BinOp::Sub | BinOp::Div | BinOp::Mod => {
            if l == r {
                l
            } else if l.base.is_scalar() && r.base.components() > 1 && l.base == r.base.scalar() {
                r
            } else if r.base.is_scalar() && l.base.components() > 1 && r.base == l.base.scalar() {
                l
            } else {
                return Err(format!("operator type mismatch {l} and {r}"));
            }
        }
        BinOp::Mul => {
            let (c1, r1) = l.base.mat_dims();
            let (c2, r2) = r.base.mat_dims();
            if c1 > 0 && c2 > 0 {
                if c1 != r2 {
                    return Err(format!("operator type mismatch {l} and {r}"));
                }
                Ty::new(Base::matrix(c2, r1).ok_or("invalid matrix product")?)
            } else if l == r {
                l
            } else if c1 > 0 && r.base.is_vector() && c1 == r.base.components() {
                Ty::new(vector_of(Base::Float, r1).ok_or("invalid matrix product")?)
            } else if c2 > 0 && l.base.is_vector() && r2 == l.base.components() {
                Ty::new(vector_of(Base::Float, c2).ok_or("invalid matrix product")?)
            } else if l.base.is_scalar()
                && r.base.components() > 1
                && (r.base.is_matrix() || same_scalar)
            {
                r
            } else if r.base.is_scalar()
                && l.base.components() > 1
                && (l.base.is_matrix() || same_scalar)
            {
                l
            } else {
                return Err(format!("operator type mismatch {l} and {r}"));
            }
        }
    };
    Ok((l, r, out))
}

// --- built-in functions -----------------------------------------------------

fn float_want(ty: Ty) -> Ty {
    Ty::new(ty.base.to_float())
}

fn bvec_of(ty: Ty) -> Option<Ty> {
    ty.base.with_scalar(Base::Bool).map(Ty::new)
}

/// Texture lookup built-ins (ES 3.00 overloads and the ES 1.00 names).
fn resolve_texture(name: &str, args: &[Ty]) -> Option<(BuiltinFn, Ty, Vec<Ty>)> {
    let (op, proj, offset) = match name {
        "texture" | "texture2D" | "textureCube" | "texture3D" => (TexOp::Implicit, false, false),
        "textureProj" | "texture2DProj" | "texture3DProj" => (TexOp::Implicit, true, false),
        "textureLod" | "texture2DLod" | "texture2DLodEXT" | "textureCubeLod"
        | "textureCubeLodEXT" | "texture3DLod" => (TexOp::Lod, false, false),
        "textureProjLod" | "texture2DProjLod" | "texture2DProjLodEXT" => (TexOp::Lod, true, false),
        "textureOffset" => (TexOp::Implicit, false, true),
        "textureProjOffset" => (TexOp::Implicit, true, true),
        "textureLodOffset" => (TexOp::Lod, false, true),
        "textureProjLodOffset" => (TexOp::Lod, true, true),
        "textureGrad" | "texture2DGradEXT" | "textureCubeGradEXT" => (TexOp::Grad, false, false),
        "textureGradOffset" => (TexOp::Grad, false, true),
        "textureProjGrad" | "texture2DProjGradEXT" => (TexOp::Grad, true, false),
        "textureProjGradOffset" => (TexOp::Grad, true, true),
        "texelFetch" => (TexOp::Fetch, false, false),
        "texelFetchOffset" => (TexOp::Fetch, false, true),
        "textureSize" => (TexOp::Size, false, false),
        _ => return None,
    };
    let sampler = *args.first()?;
    let kind = sampler.base.sampler()?;
    if sampler.is_array() {
        return None;
    }
    let legacy_dim = if name.starts_with("texture2D") {
        Some(Dim::D2)
    } else if name.starts_with("textureCube") {
        Some(Dim::Cube)
    } else if name.starts_with("texture3D") {
        Some(Dim::D3)
    } else {
        None
    };
    if let Some(dim) = legacy_dim
        && (kind.dim != dim || kind.shadow)
    {
        return None;
    }
    let float = |n: usize| vector_of(Base::Float, n).map(Ty::new);
    let int = |n: usize| vector_of(Base::Int, n).map(Ty::new);
    let mut expected = vec![sampler];
    if op == TexOp::Size {
        let lod = args.get(1)?;
        if !lod.base.is_integer() || args.len() != 2 {
            return None;
        }
        expected.push(Ty::new(Base::Int));
        let n = match kind.dim {
            Dim::D2 | Dim::Cube => 2,
            _ => 3,
        };
        let call = TexCall {
            kind,
            op,
            proj: false,
            offset: false,
            bias: false,
        };
        return Some((BuiltinFn::Tex(call), int(n)?, expected));
    }
    let dims = kind.coord_dims();
    let coord = *args.get(1)?;
    let coord_n = coord.base.components();
    if coord.is_array() {
        return None;
    }
    if op == TexOp::Fetch {
        if kind.dim == Dim::Cube || kind.shadow || !coord.base.is_integer() || coord_n != dims {
            return None;
        }
        expected.push(int(dims)?);
        expected.push(Ty::new(Base::Int));
    } else {
        if !(coord.base.is_float() || coord.base.is_integer()) {
            return None;
        }
        let base_n = dims + usize::from(kind.shadow);
        let ok = if proj {
            match (kind.dim, kind.shadow) {
                (Dim::D2, false) => coord_n == 3 || coord_n == 4,
                (Dim::D2, true) | (Dim::D3, false) => coord_n == 4,
                _ => false,
            }
        } else {
            coord_n == base_n.min(4)
        };
        if !ok {
            return None;
        }
        expected.push(float(coord_n)?);
        match op {
            TexOp::Lod => expected.push(Ty::new(Base::Float)),
            TexOp::Grad => {
                let g = if matches!(kind.dim, Dim::D3 | Dim::Cube) {
                    3
                } else {
                    2
                };
                expected.push(float(g)?);
                expected.push(float(g)?);
            }
            _ => {}
        }
    }
    if offset {
        let n = if kind.dim == Dim::D3 { 3 } else { 2 };
        expected.push(int(n)?);
    }
    let mut bias = false;
    if op == TexOp::Implicit && args.len() == expected.len() + 1 {
        expected.push(Ty::new(Base::Float));
        bias = true;
    }
    if args.len() != expected.len() {
        return None;
    }
    let ret = if kind.shadow && op != TexOp::Fetch {
        Ty::new(Base::Float)
    } else {
        Ty::new(match kind.ret {
            SamplerRet::Float => Base::Vec4,
            SamplerRet::Int => Base::IVec4,
            SamplerRet::UInt => Base::UVec4,
        })
    };
    let call = TexCall {
        kind,
        op,
        proj,
        offset,
        bias,
    };
    Some((BuiltinFn::Tex(call), ret, expected))
}

fn resolve_builtin(name: &str, args: &[Ty]) -> Option<(BuiltinFn, Ty, Vec<Ty>)> {
    if let Some(found) = resolve_texture(name, args) {
        return Some(found);
    }
    let a = |i: usize| args.get(i).copied().filter(|t| !t.is_array());
    let float_gen = |i: usize| {
        a(i).filter(|t| t.base.is_float() || t.base.is_integer())
            .map(float_want)
    };
    let compatible =
        |scalar: Ty, whole: Ty| scalar.base.components() == 1 || scalar.base == whole.base;
    // Integer overloads (abs/sign/min/max/clamp): every argument an integer
    // of the first argument's signedness.
    let integer_args = !args.is_empty()
        && args.iter().all(|t| {
            !t.is_array() && t.base.is_integer() && t.base.scalar() == args[0].base.scalar()
        });
    match name {
        "abs" | "sign" if integer_args && args[0].base.is_int() => {
            let t = args[0];
            let f = if name == "abs" {
                BuiltinFn::Abs
            } else {
                BuiltinFn::Sign
            };
            Some((f, t, vec![t]))
        }
        "min" | "max" if integer_args && args.len() == 2 => {
            let (t, y) = (args[0], args[1]);
            if !compatible(y, t) {
                return None;
            }
            let f = if name == "min" {
                BuiltinFn::Min
            } else {
                BuiltinFn::Max
            };
            Some((f, t, vec![t, y]))
        }
        "clamp" if integer_args && args.len() == 3 => {
            let (t, lo, hi) = (args[0], args[1], args[2]);
            if !compatible(lo, t) || !compatible(hi, t) {
                return None;
            }
            Some((BuiltinFn::Clamp, t, vec![t, lo, hi]))
        }
        "radians" | "degrees" | "sin" | "cos" | "tan" | "asin" | "acos" | "sinh" | "cosh"
        | "tanh" | "asinh" | "acosh" | "atanh" | "exp" | "log" | "exp2" | "log2" | "sqrt"
        | "inversesqrt" | "abs" | "sign" | "floor" | "ceil" | "trunc" | "round" | "roundEven"
        | "fract" | "dFdx" | "dFdy" | "fwidth" => {
            if args.len() != 1 {
                return None;
            }
            let t = float_gen(0)?;
            let f = match name {
                "radians" => BuiltinFn::Radians,
                "degrees" => BuiltinFn::Degrees,
                "sin" => BuiltinFn::Sin,
                "cos" => BuiltinFn::Cos,
                "tan" => BuiltinFn::Tan,
                "asin" => BuiltinFn::Asin,
                "acos" => BuiltinFn::Acos,
                "sinh" => BuiltinFn::Sinh,
                "cosh" => BuiltinFn::Cosh,
                "tanh" => BuiltinFn::Tanh,
                "asinh" => BuiltinFn::Asinh,
                "acosh" => BuiltinFn::Acosh,
                "atanh" => BuiltinFn::Atanh,
                "exp" => BuiltinFn::Exp,
                "log" => BuiltinFn::Log,
                "exp2" => BuiltinFn::Exp2,
                "log2" => BuiltinFn::Log2,
                "sqrt" => BuiltinFn::Sqrt,
                "inversesqrt" => BuiltinFn::InverseSqrt,
                "abs" => BuiltinFn::Abs,
                "sign" => BuiltinFn::Sign,
                "floor" => BuiltinFn::Floor,
                "ceil" => BuiltinFn::Ceil,
                "trunc" => BuiltinFn::Trunc,
                "round" => BuiltinFn::Round,
                "roundEven" => BuiltinFn::RoundEven,
                "fract" => BuiltinFn::Fract,
                "dFdx" => BuiltinFn::DFdx,
                "dFdy" => BuiltinFn::DFdy,
                _ => BuiltinFn::Fwidth,
            };
            Some((f, t, vec![t]))
        }
        "isnan" | "isinf" => {
            let t = float_gen(0)?;
            let f = if name == "isnan" {
                BuiltinFn::IsNan
            } else {
                BuiltinFn::IsInf
            };
            Some((f, bvec_of(t)?, vec![t]))
        }
        "floatBitsToInt" | "floatBitsToUint" => {
            let t = a(0).filter(|t| t.base.is_float())?;
            let scalar = if name == "floatBitsToInt" {
                Base::Int
            } else {
                Base::UInt
            };
            Some((
                BuiltinFn::Bits,
                Ty::new(t.base.with_scalar(scalar)?),
                vec![t],
            ))
        }
        "intBitsToFloat" => {
            let t = a(0).filter(|t| t.base.is_int())?;
            Some((BuiltinFn::Bits, float_want(t), vec![t]))
        }
        "uintBitsToFloat" => {
            let t = a(0).filter(|t| t.base.is_uint())?;
            Some((BuiltinFn::Bits, float_want(t), vec![t]))
        }
        "packSnorm2x16" | "packUnorm2x16" | "packHalf2x16" => {
            let t = a(0).filter(|t| t.base == Base::Vec2)?;
            let f = match name {
                "packSnorm2x16" => BuiltinFn::PackSnorm2x16,
                "packUnorm2x16" => BuiltinFn::PackUnorm2x16,
                _ => BuiltinFn::PackHalf2x16,
            };
            Some((f, Ty::new(Base::UInt), vec![t]))
        }
        "unpackSnorm2x16" | "unpackUnorm2x16" | "unpackHalf2x16" => {
            let t = a(0).filter(|t| t.base == Base::UInt)?;
            let f = match name {
                "unpackSnorm2x16" => BuiltinFn::UnpackSnorm2x16,
                "unpackUnorm2x16" => BuiltinFn::UnpackUnorm2x16,
                _ => BuiltinFn::UnpackHalf2x16,
            };
            Some((f, Ty::new(Base::Vec2), vec![t]))
        }
        "atan" => {
            let t = float_gen(0)?;
            if args.len() == 2 {
                Some((BuiltinFn::Atan2, t, vec![t, t]))
            } else {
                Some((BuiltinFn::Atan, t, vec![t]))
            }
        }
        "pow" => {
            let t = float_gen(0)?;
            let y = float_gen(1)?;
            if !compatible(y, t) {
                return None;
            }
            Some((BuiltinFn::Pow, t, vec![t, y]))
        }
        "mod" | "min" | "max" => {
            let t = float_gen(0)?;
            let y = float_gen(1)?;
            if !compatible(y, t) {
                return None;
            }
            let f = match name {
                "mod" => BuiltinFn::Mod,
                "min" => BuiltinFn::Min,
                _ => BuiltinFn::Max,
            };
            Some((f, t, vec![t, y]))
        }
        "clamp" => {
            let t = float_gen(0)?;
            let lo = float_gen(1)?;
            let hi = float_gen(2)?;
            if !compatible(lo, t) || !compatible(hi, t) {
                return None;
            }
            Some((BuiltinFn::Clamp, t, vec![t, lo, hi]))
        }
        "mix" => {
            let t = float_gen(0)?;
            let b = float_gen(1)?;
            if let Some(sel) = a(2).filter(|s| s.base.is_bool()) {
                if sel.base.components() != t.base.components() || b != t {
                    return None;
                }
                return Some((BuiltinFn::MixBool, t, vec![t, b, sel]));
            }
            let c = float_gen(2)?;
            if !compatible(b, t) || !compatible(c, t) {
                return None;
            }
            Some((BuiltinFn::Mix, t, vec![t, b, c]))
        }
        "step" => {
            let x = float_gen(1)?;
            let edge = float_gen(0)?;
            if !compatible(edge, x) {
                return None;
            }
            Some((BuiltinFn::Step, x, vec![edge, x]))
        }
        "smoothstep" => {
            let x = float_gen(2)?;
            let e0 = float_gen(0)?;
            let e1 = float_gen(1)?;
            if !compatible(e0, x) || !compatible(e1, x) {
                return None;
            }
            Some((BuiltinFn::SmoothStep, x, vec![e0, e1, x]))
        }
        "length" => {
            let t = float_gen(0)?;
            Some((BuiltinFn::Length, Ty::new(Base::Float), vec![t]))
        }
        "distance" => {
            let t = float_gen(0)?;
            Some((BuiltinFn::Distance, Ty::new(Base::Float), vec![t, t]))
        }
        "dot" => {
            let t = float_gen(0)?;
            Some((BuiltinFn::Dot, Ty::new(Base::Float), vec![t, t]))
        }
        "cross" => {
            let t = float_gen(0)?;
            if t.base != Base::Vec3 {
                return None;
            }
            Some((BuiltinFn::Cross, Ty::new(Base::Vec3), vec![t, t]))
        }
        "normalize" => {
            let t = float_gen(0)?;
            Some((BuiltinFn::Normalize, t, vec![t]))
        }
        "faceforward" => {
            let t = float_gen(0)?;
            Some((BuiltinFn::FaceForward, t, vec![t, t, t]))
        }
        "reflect" => {
            let t = float_gen(0)?;
            Some((BuiltinFn::Reflect, t, vec![t, t]))
        }
        "refract" => {
            let t = float_gen(0)?;
            Some((BuiltinFn::Refract, t, vec![t, t, Ty::new(Base::Float)]))
        }
        "matrixCompMult" => {
            let t = a(0).filter(|t| t.base.is_matrix())?;
            Some((BuiltinFn::MatrixCompMult, t, vec![t, t]))
        }
        "transpose" => {
            let t = a(0).filter(|t| t.base.is_matrix())?;
            let (cols, rows) = t.base.mat_dims();
            Some((
                BuiltinFn::Transpose,
                Ty::new(Base::matrix(rows, cols)?),
                vec![t],
            ))
        }
        "determinant" | "inverse" => {
            let t = a(0).filter(|t| {
                let (c, r) = t.base.mat_dims();
                c > 0 && c == r
            })?;
            if name == "determinant" {
                Some((BuiltinFn::Determinant, Ty::new(Base::Float), vec![t]))
            } else {
                Some((BuiltinFn::Inverse, t, vec![t]))
            }
        }
        "outerProduct" => {
            let c = float_gen(0).filter(|t| t.base.is_vector())?;
            let r = float_gen(1).filter(|t| t.base.is_vector())?;
            let m = Base::matrix(r.base.components(), c.base.components())?;
            Some((BuiltinFn::OuterProduct, Ty::new(m), vec![c, r]))
        }
        "lessThan" | "lessThanEqual" | "greaterThan" | "greaterThanEqual" | "equal"
        | "notEqual" => {
            let t = a(0)?;
            if !t.base.is_vector() {
                return None;
            }
            if t.base.is_bool() && !matches!(name, "equal" | "notEqual") {
                return None;
            }
            let b = bvec_of(t)?;
            let f = match name {
                "lessThan" => BuiltinFn::LessThan,
                "lessThanEqual" => BuiltinFn::LessThanEqual,
                "greaterThan" => BuiltinFn::GreaterThan,
                "greaterThanEqual" => BuiltinFn::GreaterThanEqual,
                "equal" => BuiltinFn::EqualVec,
                _ => BuiltinFn::NotEqualVec,
            };
            Some((f, b, vec![t, t]))
        }
        "any" | "all" => {
            let t = a(0).filter(|t| t.base.is_bool() && t.base.is_vector())?;
            let f = if name == "any" {
                BuiltinFn::Any
            } else {
                BuiltinFn::All
            };
            Some((f, Ty::new(Base::Bool), vec![t]))
        }
        "not" => {
            let t = a(0).filter(|t| t.base.is_bool() && t.base.is_vector())?;
            Some((BuiltinFn::Not, t, vec![t]))
        }
        _ => None,
    }
}
