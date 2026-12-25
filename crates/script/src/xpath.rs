//! XPath 1.0 (`document.evaluate`): lexer, parser and evaluator over the DOM
//! arena, with the results Blink gives — HTML names match without regard to
//! case, numbers print with six significant digits, an unknown variable is
//! the empty string, the namespace axis is empty.

use std::collections::HashSet;

use lumen_common::dom::xml::{HTML_NS, XML_NS, XMLNS_NS, XmlNode, split_name};
use lumen_common::dom::xml_parse::{is_name_char, is_name_start};
use lumen_common::dom::{Document, Namespace, NodeData, NodeId};

/// Operators per expression and expressions inside each other: parsing,
/// evaluation and dropping recurse over them.
const MAX_OPERATORS: usize = 1000;
const MAX_DEPTH: usize = 100;

/// A node or one attribute (`attr`: its index).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Item {
    pub node: NodeId,
    pub attr: Option<u32>,
}

impl Item {
    pub fn node(node: NodeId) -> Item {
        Item { node, attr: None }
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Error {
    Syntax,
    /// A non-node-set where the grammar needs a node set.
    Conversion,
}

type Res<T> = Result<T, Error>;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Axis {
    Ancestor,
    AncestorOrSelf,
    Attribute,
    Child,
    Descendant,
    DescendantOrSelf,
    Following,
    FollowingSibling,
    Namespace,
    Parent,
    Preceding,
    PrecedingSibling,
    SelfNode,
}

#[derive(Clone, Debug, PartialEq)]
enum Test {
    Any,
    Text,
    Comment,
    Instruction(Option<String>),
    /// `prefix` indexes [`Expression::prefixes`]; `name` `None` is `*`.
    Name {
        prefix: Option<usize>,
        name: Option<String>,
    },
}

#[derive(Debug)]
struct Step {
    axis: Axis,
    test: Test,
    predicates: Vec<Expr>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Op {
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Func {
    Last,
    Position,
    Count,
    Id,
    LocalName,
    NamespaceUri,
    Name,
    Str,
    Concat,
    StartsWith,
    Contains,
    SubstringBefore,
    SubstringAfter,
    Substring,
    StringLength,
    NormalizeSpace,
    Translate,
    Boolean,
    Not,
    True,
    False,
    Lang,
    Number,
    Sum,
    Floor,
    Ceiling,
    Round,
}

/// Function, name, fewest and most arguments.
const FUNCTIONS: &[(Func, &str, usize, usize)] = &[
    (Func::Last, "last", 0, 0),
    (Func::Position, "position", 0, 0),
    (Func::Count, "count", 1, 1),
    (Func::Id, "id", 1, 1),
    (Func::LocalName, "local-name", 0, 1),
    (Func::NamespaceUri, "namespace-uri", 0, 1),
    (Func::Name, "name", 0, 1),
    (Func::Str, "string", 0, 1),
    (Func::Concat, "concat", 2, usize::MAX),
    (Func::StartsWith, "starts-with", 2, 2),
    (Func::Contains, "contains", 2, 2),
    (Func::SubstringBefore, "substring-before", 2, 2),
    (Func::SubstringAfter, "substring-after", 2, 2),
    (Func::Substring, "substring", 2, 3),
    (Func::StringLength, "string-length", 0, 1),
    (Func::NormalizeSpace, "normalize-space", 0, 1),
    (Func::Translate, "translate", 3, 3),
    (Func::Boolean, "boolean", 1, 1),
    (Func::Not, "not", 1, 1),
    (Func::True, "true", 0, 0),
    (Func::False, "false", 0, 0),
    (Func::Lang, "lang", 1, 1),
    (Func::Number, "number", 0, 1),
    (Func::Sum, "sum", 1, 1),
    (Func::Floor, "floor", 1, 1),
    (Func::Ceiling, "ceiling", 1, 1),
    (Func::Round, "round", 1, 1),
];

#[derive(Debug)]
enum Expr {
    Number(f64),
    Literal(String),
    Variable,
    Call(Func, Vec<Expr>),
    Negate(Box<Expr>),
    Binary(Op, Box<Expr>, Box<Expr>),
    Union(Box<Expr>, Box<Expr>),
    Filter(Box<Expr>, Vec<Expr>),
    Path {
        start: Option<Box<Expr>>,
        absolute: bool,
        steps: Vec<Step>,
    },
}

/// A compiled expression.
#[derive(Debug)]
pub(crate) struct Expression {
    root: Expr,
    /// Prefixes used in name tests, in order of first use.
    pub prefixes: Vec<String>,
}

// --- lexer ------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Number(f64),
    Literal(String),
    Variable,
    Axis(Axis),
    /// `comment`/`text`/`node`/`processing-instruction` before `(`.
    NodeType(&'static str),
    Function(Func),
    Name(Option<String>, Option<String>),
    Op(Op),
    Minus,
    Union,
    Slash,
    DoubleSlash,
    Open,
    Close,
    OpenBracket,
    CloseBracket,
    At,
    Comma,
    Dot,
    DoubleDot,
}

const AXES: &[(&str, Axis)] = &[
    ("ancestor", Axis::Ancestor),
    ("ancestor-or-self", Axis::AncestorOrSelf),
    ("attribute", Axis::Attribute),
    ("child", Axis::Child),
    ("descendant", Axis::Descendant),
    ("descendant-or-self", Axis::DescendantOrSelf),
    ("following", Axis::Following),
    ("following-sibling", Axis::FollowingSibling),
    ("namespace", Axis::Namespace),
    ("parent", Axis::Parent),
    ("preceding", Axis::Preceding),
    ("preceding-sibling", Axis::PrecedingSibling),
    ("self", Axis::SelfNode),
];
const NODE_TYPES: &[&str] = &["comment", "text", "processing-instruction", "node"];

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}

struct Lexer<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> Lexer<'a> {
    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn eat(&mut self, s: &str) -> bool {
        let hit = self.rest().starts_with(s);
        if hit {
            self.pos += s.len();
        }
        hit
    }

    fn space(&mut self) {
        let rest = self.rest();
        self.pos += rest.len() - rest.trim_start_matches(is_space).len();
    }

    fn ncname(&mut self) -> Res<&'a str> {
        let rest = self.rest();
        if !rest.starts_with(|c| c != ':' && is_name_start(c)) {
            return Err(Error::Syntax);
        }
        let end = rest
            .find(|c| c == ':' || !is_name_char(c))
            .unwrap_or(rest.len());
        self.pos += end;
        Ok(&rest[..end])
    }

    /// XPath 1.0 §3.7; `operator`: the preceding token ends an operand.
    fn next(&mut self, operator: bool) -> Res<Option<Token>> {
        self.space();
        let rest = self.rest();
        let Some(c) = rest.chars().next() else {
            return Ok(None);
        };
        const SYMBOLS: &[(&str, Token)] = &[
            ("//", Token::DoubleSlash),
            ("/", Token::Slash),
            ("..", Token::DoubleDot),
            ("(", Token::Open),
            (")", Token::Close),
            ("[", Token::OpenBracket),
            ("]", Token::CloseBracket),
            ("@", Token::At),
            (",", Token::Comma),
            ("|", Token::Union),
            ("+", Token::Op(Op::Add)),
            ("-", Token::Minus),
            ("!=", Token::Op(Op::Ne)),
            ("=", Token::Op(Op::Eq)),
            ("<=", Token::Op(Op::Le)),
            ("<", Token::Op(Op::Lt)),
            (">=", Token::Op(Op::Ge)),
            (">", Token::Op(Op::Gt)),
        ];
        let number = rest.trim_start_matches(|c: char| c.is_ascii_digit());
        let digits = rest.len() - number.len();
        let fraction = number
            .strip_prefix('.')
            .map(|f| f.len() - f.trim_start_matches(|c: char| c.is_ascii_digit()).len());
        if digits > 0 || fraction.is_some_and(|f| f > 0) {
            let len = digits + fraction.map_or(0, |f| f + 1);
            self.pos += len;
            return Ok(Some(Token::Number(
                rest[..len].parse().map_err(|_| Error::Syntax)?,
            )));
        }
        if let Some((s, t)) = SYMBOLS.iter().find(|(s, _)| rest.starts_with(s)) {
            self.pos += s.len();
            return Ok(Some(t.clone()));
        }
        match c {
            '.' => {
                self.pos += 1;
                return Ok(Some(Token::Dot));
            }
            '"' | '\'' => {
                let end = rest[1..].find(c).ok_or(Error::Syntax)?;
                self.pos += end + 2;
                return Ok(Some(Token::Literal(rest[1..end + 1].to_owned())));
            }
            '$' => {
                self.pos += 1;
                self.ncname()?;
                if self.eat(":") {
                    self.ncname()?;
                }
                return Ok(Some(Token::Variable));
            }
            '*' => {
                self.pos += 1;
                return Ok(Some(if operator {
                    Token::Op(Op::Mul)
                } else {
                    Token::Name(None, None)
                }));
            }
            _ => {}
        }
        let name = self.ncname()?;
        if operator {
            return Ok(Some(Token::Op(match name {
                "and" => Op::And,
                "or" => Op::Or,
                "mod" => Op::Mod,
                "div" => Op::Div,
                _ => return Err(Error::Syntax),
            })));
        }
        let after = self.pos;
        self.space();
        if self.eat("::") {
            let axis = AXES.iter().find(|(n, _)| *n == name);
            return Ok(Some(Token::Axis(axis.ok_or(Error::Syntax)?.1)));
        }
        if self.rest().starts_with('(') {
            if let Some(t) = NODE_TYPES.iter().find(|t| **t == name) {
                return Ok(Some(Token::NodeType(t)));
            }
            let f = FUNCTIONS.iter().find(|f| f.1 == name);
            return Ok(Some(Token::Function(f.ok_or(Error::Syntax)?.0)));
        }
        self.pos = after;
        if self.eat(":") {
            if self.eat("*") {
                return Ok(Some(Token::Name(Some(name.to_owned()), None)));
            }
            let local = self.ncname()?;
            self.space();
            if self.rest().starts_with('(') {
                return Err(Error::Syntax);
            }
            return Ok(Some(Token::Name(
                Some(name.to_owned()),
                Some(local.to_owned()),
            )));
        }
        Ok(Some(Token::Name(None, Some(name.to_owned()))))
    }
}

/// Whether a `*` or name after `t` is an operator.
fn ends_operand(t: &Token) -> bool {
    matches!(
        t,
        Token::Number(_)
            | Token::Literal(_)
            | Token::Variable
            | Token::Name(..)
            | Token::Close
            | Token::CloseBracket
            | Token::Dot
            | Token::DoubleDot
    )
}

// --- parser -----------------------------------------------------------------

struct Parser {
    tokens: std::iter::Peekable<std::vec::IntoIter<Token>>,
    prefixes: Vec<String>,
    operators: usize,
    depth: usize,
}

pub(crate) fn compile(src: &str) -> Res<Expression> {
    let mut lexer = Lexer { src, pos: 0 };
    let mut tokens: Vec<Token> = Vec::new();
    while let Some(t) = lexer.next(tokens.last().is_some_and(ends_operand))? {
        tokens.push(t);
    }
    let mut p = Parser {
        tokens: tokens.into_iter().peekable(),
        prefixes: Vec::new(),
        operators: 0,
        depth: 0,
    };
    let root = p.expr(0)?;
    if p.tokens.next().is_some() {
        return Err(Error::Syntax);
    }
    Ok(Expression {
        root,
        prefixes: p.prefixes,
    })
}

/// Binary operators by precedence, loosest first.
const LEVELS: &[&[Op]] = &[
    &[Op::Or],
    &[Op::And],
    &[Op::Eq, Op::Ne],
    &[Op::Lt, Op::Le, Op::Gt, Op::Ge],
    &[Op::Add, Op::Sub],
    &[Op::Mul, Op::Div, Op::Mod],
];

impl Parser {
    fn eat(&mut self, t: &Token) -> bool {
        self.tokens.next_if_eq(t).is_some()
    }

    fn expect(&mut self, t: &Token) -> Res<()> {
        self.eat(t).then_some(()).ok_or(Error::Syntax)
    }

    fn operator(&mut self) -> Res<()> {
        self.operators += 1;
        if self.operators > MAX_OPERATORS {
            return Err(Error::Syntax);
        }
        Ok(())
    }

    /// An expression inside parentheses, a predicate or an argument list.
    fn inner(&mut self) -> Res<Expr> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(Error::Syntax);
        }
        let e = self.expr(0);
        self.depth -= 1;
        e
    }

    fn expr(&mut self, level: usize) -> Res<Expr> {
        let Some(ops) = LEVELS.get(level) else {
            return self.unary();
        };
        let mut left = self.expr(level + 1)?;
        while let Some(op) = self
            .tokens
            .peek()
            .and_then(|t| match t {
                Token::Op(op) => Some(*op),
                Token::Minus => Some(Op::Sub),
                _ => None,
            })
            .filter(|op| ops.contains(op))
        {
            self.tokens.next();
            self.operator()?;
            let right = self.expr(level + 1)?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn unary(&mut self) -> Res<Expr> {
        let mut negated = false;
        let mut any = false;
        while self.eat(&Token::Minus) {
            negated = !negated;
            any = true;
        }
        let mut e = self.path()?;
        while self.eat(&Token::Union) {
            self.operator()?;
            e = Expr::Union(Box::new(e), Box::new(self.path()?));
        }
        if any {
            e = Expr::Negate(Box::new(e));
            if !negated {
                e = Expr::Negate(Box::new(e));
            }
        }
        Ok(e)
    }

    fn starts_step(&mut self) -> bool {
        matches!(
            self.tokens.peek(),
            Some(
                Token::Name(..)
                    | Token::Axis(_)
                    | Token::NodeType(_)
                    | Token::At
                    | Token::Dot
                    | Token::DoubleDot
            )
        )
    }

    fn path(&mut self) -> Res<Expr> {
        let mut steps = Vec::new();
        let absolute = matches!(self.tokens.peek(), Some(Token::Slash | Token::DoubleSlash));
        if absolute {
            if self.eat(&Token::Slash) {
                if self.starts_step() {
                    self.steps(&mut steps)?;
                }
            } else {
                self.tokens.next();
                steps.push(any_descendant());
                self.steps(&mut steps)?;
            }
        } else if self.starts_step() {
            self.steps(&mut steps)?;
        } else {
            let mut e = self.primary()?;
            let predicates = self.predicates()?;
            if !predicates.is_empty() {
                e = Expr::Filter(Box::new(e), predicates);
            }
            if self.eat(&Token::Slash) {
                self.steps(&mut steps)?;
            } else if self.eat(&Token::DoubleSlash) {
                steps.push(any_descendant());
                self.steps(&mut steps)?;
            } else {
                return Ok(e);
            }
            return Ok(Expr::Path {
                start: Some(Box::new(e)),
                absolute: false,
                steps: merge_descendant(steps),
            });
        }
        Ok(Expr::Path {
            start: None,
            absolute,
            steps: merge_descendant(steps),
        })
    }

    fn primary(&mut self) -> Res<Expr> {
        Ok(match self.tokens.next().ok_or(Error::Syntax)? {
            Token::Number(n) => Expr::Number(n),
            Token::Literal(s) => Expr::Literal(s),
            Token::Variable => Expr::Variable,
            Token::Open => {
                let e = self.inner()?;
                self.expect(&Token::Close)?;
                e
            }
            Token::Function(f) => {
                self.expect(&Token::Open)?;
                let mut args = Vec::new();
                if !self.eat(&Token::Close) {
                    loop {
                        args.push(self.inner()?);
                        if !self.eat(&Token::Comma) {
                            break;
                        }
                    }
                    self.expect(&Token::Close)?;
                }
                let fits = FUNCTIONS
                    .iter()
                    .any(|&(g, _, min, max)| g == f && (min..=max).contains(&args.len()));
                if !fits {
                    return Err(Error::Syntax);
                }
                Expr::Call(f, args)
            }
            _ => return Err(Error::Syntax),
        })
    }

    fn predicates(&mut self) -> Res<Vec<Expr>> {
        let mut out = Vec::new();
        while self.eat(&Token::OpenBracket) {
            out.push(self.inner()?);
            self.expect(&Token::CloseBracket)?;
        }
        Ok(out)
    }

    fn steps(&mut self, out: &mut Vec<Step>) -> Res<()> {
        loop {
            out.push(self.step()?);
            if self.eat(&Token::DoubleSlash) {
                out.push(any_descendant());
            } else if !self.eat(&Token::Slash) {
                return Ok(());
            }
        }
    }

    fn step(&mut self) -> Res<Step> {
        let bare = |axis| Step {
            axis,
            test: Test::Any,
            predicates: Vec::new(),
        };
        if self.eat(&Token::Dot) {
            return Ok(bare(Axis::SelfNode));
        }
        if self.eat(&Token::DoubleDot) {
            return Ok(bare(Axis::Parent));
        }
        let axis = if self.eat(&Token::At) {
            Axis::Attribute
        } else if let Some(&Token::Axis(a)) = self.tokens.peek() {
            self.tokens.next();
            a
        } else {
            Axis::Child
        };
        let test = match self.tokens.next().ok_or(Error::Syntax)? {
            Token::Name(prefix, name) => Test::Name {
                prefix: prefix.map(|p| {
                    let known = self.prefixes.iter().position(|q| *q == p);
                    known.unwrap_or_else(|| {
                        self.prefixes.push(p);
                        self.prefixes.len() - 1
                    })
                }),
                name,
            },
            Token::NodeType(t) => {
                self.expect(&Token::Open)?;
                let mut target = None;
                if t == "processing-instruction"
                    && let Some(Token::Literal(_)) = self.tokens.peek()
                    && let Some(Token::Literal(l)) = self.tokens.next()
                {
                    target = Some(l);
                }
                self.expect(&Token::Close)?;
                match t {
                    "comment" => Test::Comment,
                    "text" => Test::Text,
                    "node" => Test::Any,
                    _ => Test::Instruction(target.filter(|t| !t.is_empty())),
                }
            }
            _ => return Err(Error::Syntax),
        };
        Ok(Step {
            axis,
            test,
            predicates: self.predicates()?,
        })
    }
}

fn any_descendant() -> Step {
    Step {
        axis: Axis::DescendantOrSelf,
        test: Test::Any,
        predicates: Vec::new(),
    }
}

/// `//x` as one descendant step when `x`'s predicates do not depend on the
/// position among its siblings (also Blink's rule, so the order of an
/// unordered result agrees).
fn merge_descendant(steps: Vec<Step>) -> Vec<Step> {
    let mut out: Vec<Step> = Vec::with_capacity(steps.len());
    for mut s in steps {
        if s.axis == Axis::Child
            && !s.predicates.iter().any(positional)
            && let Some(last) = out.last()
            && last.axis == Axis::DescendantOrSelf
            && last.test == Test::Any
            && last.predicates.is_empty()
        {
            out.pop();
            s.axis = Axis::Descendant;
        }
        out.push(s);
    }
    out
}

fn positional(predicate: &Expr) -> bool {
    is_number(predicate) || uses_position(predicate)
}

fn is_number(e: &Expr) -> bool {
    match e {
        Expr::Number(_) | Expr::Negate(_) => true,
        Expr::Binary(op, ..) => matches!(op, Op::Add | Op::Sub | Op::Mul | Op::Div | Op::Mod),
        Expr::Call(f, _) => matches!(
            f,
            Func::Last
                | Func::Position
                | Func::Count
                | Func::StringLength
                | Func::Number
                | Func::Sum
                | Func::Floor
                | Func::Ceiling
                | Func::Round
        ),
        _ => false,
    }
}

/// `position()`/`last()` of the predicate's own context.
fn uses_position(e: &Expr) -> bool {
    match e {
        Expr::Call(Func::Last | Func::Position, _) => true,
        Expr::Call(_, args) => args.iter().any(uses_position),
        Expr::Negate(a) => uses_position(a),
        Expr::Binary(_, a, b) | Expr::Union(a, b) => uses_position(a) || uses_position(b),
        Expr::Filter(a, _) => uses_position(a),
        Expr::Path { start, .. } => start.as_deref().is_some_and(uses_position),
        Expr::Number(_) | Expr::Literal(_) | Expr::Variable => false,
    }
}

// --- evaluation -------------------------------------------------------------

#[derive(Debug, PartialEq)]
pub(crate) enum Value {
    Number(f64),
    Text(String),
    Bool(bool),
    Nodes(NodeSet),
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct NodeSet {
    pub items: Vec<Item>,
    /// Known to be in document order.
    sorted: bool,
}

#[derive(Clone, Copy)]
struct Context {
    item: Item,
    position: usize,
    size: usize,
}

/// One evaluation: the document does not change meanwhile.
pub(crate) struct Evaluator<'d> {
    doc: &'d Document,
    expression: &'d Expression,
    /// Namespace URIs of `expression.prefixes`.
    uris: &'d [String],
    /// The context node is in an HTML document.
    html: bool,
    /// Preorder index by node, built when an order is first needed.
    order: std::cell::OnceCell<Vec<u32>>,
    /// The root of the context node's tree.
    top: NodeId,
    /// Where absolute paths start: the document, also from a shadow tree.
    root: NodeId,
}

impl<'d> Evaluator<'d> {
    pub fn new(
        doc: &'d Document,
        expression: &'d Expression,
        uris: &'d [String],
        context: Item,
    ) -> Evaluator<'d> {
        let mut top = context.node;
        while let Some(p) = parent(doc, Item::node(top)) {
            top = p;
        }
        Evaluator {
            doc,
            expression,
            uris,
            html: !doc.in_xml_tree(context.node),
            order: std::cell::OnceCell::new(),
            top,
            root: if doc.is_connected(top) {
                NodeId::ROOT
            } else {
                top
            },
        }
    }

    pub fn evaluate(&self, context: Item) -> Res<Value> {
        self.eval(
            &self.expression.root,
            Context {
                item: context,
                position: 1,
                size: 1,
            },
        )
    }

    /// Put `set` in document order.
    pub fn sort(&self, set: &mut NodeSet) {
        if !set.sorted {
            set.items.sort_by_key(|i| self.order_of(*i));
            set.sorted = true;
        }
    }

    pub fn first(&self, set: &NodeSet) -> Option<Item> {
        if set.sorted {
            set.items.first().copied()
        } else {
            set.items.iter().copied().min_by_key(|i| self.order_of(*i))
        }
    }

    fn order_of(&self, i: Item) -> (u32, u32) {
        let order = self.order.get_or_init(|| {
            let mut order = vec![u32::MAX; self.doc.len()];
            let mut next = 0;
            let trees = [Some(self.root), Some(self.top).filter(|t| *t != self.root)];
            for tree in trees.into_iter().flatten() {
                for n in std::iter::once(tree).chain(self.doc.descendants(tree)) {
                    order[n.index()] = next;
                    next += 1;
                }
            }
            order
        });
        (order[i.node.index()], i.attr.map_or(0, |a| a + 1))
    }

    fn eval(&self, e: &Expr, cx: Context) -> Res<Value> {
        Ok(match e {
            Expr::Number(n) => Value::Number(*n),
            Expr::Literal(s) => Value::Text(s.clone()),
            Expr::Variable => Value::Text(String::new()),
            Expr::Negate(a) => Value::Number(-self.number(a, cx)?),
            Expr::Binary(op, a, b) => self.binary(*op, a, b, cx)?,
            Expr::Union(a, b) => {
                let mut a = self.nodes(a, cx)?;
                let b = self.nodes(b, cx)?;
                let seen: HashSet<Item> = a.items.iter().copied().collect();
                a.sorted = a.items.is_empty() && b.sorted || b.items.is_empty() && a.sorted;
                a.items
                    .extend(b.items.into_iter().filter(|i| !seen.contains(i)));
                Value::Nodes(a)
            }
            Expr::Filter(a, predicates) => {
                let mut set = self.nodes(a, cx)?;
                self.sort(&mut set);
                for p in predicates {
                    self.filter(&mut set.items, p)?;
                }
                Value::Nodes(set)
            }
            Expr::Path {
                start,
                absolute,
                steps,
            } => {
                let set = match start {
                    Some(s) => self.nodes(s, cx)?,
                    None => NodeSet {
                        items: vec![if *absolute {
                            self.root(cx.item)
                        } else {
                            cx.item
                        }],
                        sorted: true,
                    },
                };
                Value::Nodes(self.path(set, steps)?)
            }
            Expr::Call(f, args) => self.call(*f, args, cx)?,
        })
    }

    /// An attribute's root is itself: Blink's attributes have no parent node.
    fn root(&self, i: Item) -> Item {
        if i.attr.is_some() {
            i
        } else {
            Item::node(self.root)
        }
    }

    fn nodes(&self, e: &Expr, cx: Context) -> Res<NodeSet> {
        match self.eval(e, cx)? {
            Value::Nodes(s) => Ok(s),
            _ => Err(Error::Conversion),
        }
    }

    fn number(&self, e: &Expr, cx: Context) -> Res<f64> {
        Ok(self.to_number(&self.eval(e, cx)?))
    }

    fn text(&self, e: &Expr, cx: Context) -> Res<String> {
        Ok(self.to_text(self.eval(e, cx)?))
    }

    fn truth(&self, e: &Expr, cx: Context) -> Res<bool> {
        Ok(to_bool(&self.eval(e, cx)?))
    }

    pub fn to_number(&self, v: &Value) -> f64 {
        match v {
            Value::Number(n) => *n,
            Value::Bool(b) => f64::from(*b),
            Value::Text(s) => parse_number(s),
            Value::Nodes(s) => self
                .first(s)
                .map_or(f64::NAN, |i| parse_number(&self.string_value(i))),
        }
    }

    pub fn to_text(&self, v: Value) -> String {
        match v {
            Value::Number(n) => format_number(n),
            Value::Bool(b) => b.to_string(),
            Value::Text(s) => s,
            Value::Nodes(s) => self
                .first(&s)
                .map_or_else(String::new, |i| self.string_value(i)),
        }
    }

    fn string_value(&self, i: Item) -> String {
        if let Some(a) = self.attribute(i) {
            return a.value.clone();
        }
        match &self.doc.node(i.node).data {
            NodeData::Text(t) | NodeData::Comment(t) => t.clone(),
            _ => {
                let mut out = String::new();
                let mut walk = Walk::below(self.doc, i.node);
                while let Some(n) = walk.next() {
                    if let NodeData::Text(t) = &self.doc.node(n).data {
                        out.push_str(t);
                    }
                }
                out
            }
        }
    }

    fn attribute(&self, i: Item) -> Option<&'d lumen_common::dom::Attribute> {
        self.doc.element(i.node)?.attrs.get(i.attr? as usize)
    }

    fn filter(&self, items: &mut Vec<Item>, predicate: &Expr) -> Res<()> {
        let size = items.len();
        let mut position = 0;
        let mut failed = None;
        items.retain(|&item| {
            position += 1;
            if failed.is_some() {
                return false;
            }
            let cx = Context {
                item,
                position,
                size,
            };
            match self.eval(predicate, cx) {
                Ok(Value::Number(n)) => n == position as f64,
                Ok(v) => to_bool(&v),
                Err(e) => {
                    failed = Some(e);
                    false
                }
            }
        });
        failed.map_or(Ok(()), Err)
    }

    fn path(&self, mut set: NodeSet, steps: &[Step]) -> Res<NodeSet> {
        // No item is inside another's subtree.
        let mut disjoint = set.items.len() <= 1;
        let mut buffer = Vec::new();
        for step in steps {
            let forward = matches!(
                step.axis,
                Axis::Child
                    | Axis::SelfNode
                    | Axis::Descendant
                    | Axis::DescendantOrSelf
                    | Axis::Attribute
            );
            let single = set.items.len() <= 1;
            let check = !single && (!disjoint || !forward);
            let reverse = matches!(
                step.axis,
                Axis::Ancestor | Axis::AncestorOrSelf | Axis::Preceding | Axis::PrecedingSibling
            );
            let mut seen = HashSet::new();
            let mut out = Vec::new();
            for &i in &set.items {
                buffer.clear();
                self.walk(step, i, &mut buffer);
                for p in &step.predicates {
                    self.filter(&mut buffer, p)?;
                }
                if check {
                    out.extend(buffer.iter().copied().filter(|i| seen.insert(*i)));
                } else {
                    out.extend_from_slice(&buffer);
                }
            }
            disjoint = disjoint && matches!(step.axis, Axis::Child | Axis::SelfNode);
            set = NodeSet {
                sorted: out.len() <= 1 || set.sorted && !check && !reverse,
                items: out,
            };
        }
        Ok(set)
    }

    /// The nodes of `step`'s axis from `i` that pass its node test, in axis
    /// order.
    fn walk(&self, step: &Step, i: Item, out: &mut Vec<Item>) {
        let doc = self.doc;
        let mut push = |n: NodeId| {
            if self.matches(&step.test, n) {
                out.push(Item::node(n));
            }
        };
        let siblings = |mut next: Option<NodeId>,
                        step: fn(&lumen_common::dom::Node) -> Option<NodeId>,
                        push: &mut dyn FnMut(NodeId)| {
            while let Some(n) = next {
                push(n);
                next = step(doc.node(n));
            }
        };
        match step.axis {
            Axis::Child => {
                if i.attr.is_none() && !hides_children(doc, i.node) {
                    siblings(
                        doc.node(i.node).first_child(),
                        |n| n.next_sibling(),
                        &mut push,
                    );
                }
            }
            Axis::Descendant | Axis::DescendantOrSelf => {
                if step.axis == Axis::DescendantOrSelf {
                    self.walk_self(&step.test, i, out);
                }
                if i.attr.is_none() {
                    let mut walk = Walk::below(doc, i.node);
                    while let Some(n) = walk.next() {
                        if self.matches(&step.test, n) {
                            out.push(Item::node(n));
                        }
                    }
                }
            }
            Axis::Parent => {
                if let Some(p) = parent(doc, i) {
                    push(p);
                }
            }
            Axis::Ancestor | Axis::AncestorOrSelf => {
                if step.axis == Axis::AncestorOrSelf {
                    self.walk_self(&step.test, i, out);
                }
                let mut next = parent(doc, i);
                while let Some(p) = next {
                    if self.matches(&step.test, p) {
                        out.push(Item::node(p));
                    }
                    next = parent(doc, Item::node(p));
                }
            }
            Axis::FollowingSibling => {
                if i.attr.is_none() && parent(doc, i).is_some() {
                    siblings(
                        doc.node(i.node).next_sibling(),
                        |n| n.next_sibling(),
                        &mut push,
                    );
                }
            }
            Axis::PrecedingSibling => {
                if i.attr.is_none() && parent(doc, i).is_some() {
                    siblings(
                        doc.node(i.node).prev_sibling(),
                        |n| n.prev_sibling(),
                        &mut push,
                    );
                }
            }
            Axis::Following => {
                let mut walk = Walk {
                    doc,
                    top: self.top,
                    at: Some(i.node),
                    skip: i.attr.is_none(),
                };
                while let Some(n) = walk.next() {
                    push(n);
                }
            }
            Axis::Preceding => {
                // Before `i.node` in reverse document order, without its
                // ancestors.
                let mut n = i.node;
                while let Some(p) = parent(doc, Item::node(n)) {
                    let mut next = doc.node(n).prev_sibling();
                    while let Some(s) = next {
                        let mut inside = vec![s];
                        let mut walk = Walk::below(doc, s);
                        while let Some(d) = walk.next() {
                            inside.push(d);
                        }
                        inside.into_iter().rev().for_each(&mut push);
                        next = doc.node(s).prev_sibling();
                    }
                    n = p;
                }
            }
            Axis::SelfNode => self.walk_self(&step.test, i, out),
            Axis::Attribute => self.walk_attributes(&step.test, i, out),
            Axis::Namespace => {}
        }
    }

    fn walk_self(&self, test: &Test, i: Item, out: &mut Vec<Item>) {
        let hit = match i.attr {
            Some(_) => *test == Test::Any,
            None => self.matches(test, i.node),
        };
        if hit {
            out.push(i);
        }
    }

    fn walk_attributes(&self, test: &Test, i: Item, out: &mut Vec<Item>) {
        let Some(e) = self.doc.element(i.node).filter(|_| i.attr.is_none()) else {
            return;
        };
        if e.name.starts_with('#') {
            return;
        }
        let (prefix, name) = match test {
            Test::Any => (None, None),
            Test::Name { prefix, name } => (*prefix, name.as_deref()),
            _ => return,
        };
        let wanted = prefix.map(|p| self.uris[p].as_str());
        let fold = self.html && e.namespace == Namespace::Html;
        for (at, a) in e.attrs.iter().enumerate() {
            let uri = self.doc.attribute_namespace(i.node, &a.name);
            if uri == XMLNS_NS {
                continue;
            }
            let local = if uri.is_empty() {
                a.name.as_str()
            } else {
                split_name(&a.name).1
            };
            let hit = match name {
                None => wanted.is_none_or(|w| w == uri),
                Some(n) => {
                    wanted.unwrap_or("") == uri
                        && (local == n || fold && local.eq_ignore_ascii_case(n))
                }
            };
            if hit {
                out.push(Item {
                    node: i.node,
                    attr: Some(at as u32),
                });
            }
        }
    }

    fn matches(&self, test: &Test, n: NodeId) -> bool {
        let data = &self.doc.node(n).data;
        match test {
            Test::Any => true,
            Test::Text => matches!(data, NodeData::Text(_)),
            Test::Comment => matches!(data, NodeData::Comment(_)) && self.instruction(n).is_none(),
            Test::Instruction(target) => self
                .instruction(n)
                .is_some_and(|t| target.as_deref().is_none_or(|w| w == t)),
            Test::Name { prefix, name } => {
                let NodeData::Element(e) = data else {
                    return false;
                };
                if e.name.starts_with('#') {
                    return false;
                }
                let wanted = prefix.map(|p| self.uris[p].as_str());
                let uri = || self.doc.namespace_uri(e.namespace);
                match name {
                    None => wanted.is_none_or(|w| w.is_empty() || w == uri()),
                    // A prefix bound to no namespace names nothing.
                    Some(_) if wanted == Some("") => false,
                    Some(name) if !self.html => e.name == *name && wanted.unwrap_or("") == uri(),
                    // In HTML documents an unprefixed name means an HTML
                    // element.
                    Some(name) if e.namespace == Namespace::Html => {
                        e.name.eq_ignore_ascii_case(name) && wanted.is_none_or(|w| w == HTML_NS)
                    }
                    Some(name) => e.name == *name && wanted == Some(uri()),
                }
            }
        }
    }

    fn instruction(&self, n: NodeId) -> Option<&'d str> {
        match self.doc.xml_node(n)? {
            XmlNode::Instruction { target } => Some(target),
            _ => None,
        }
    }

    fn binary(&self, op: Op, a: &Expr, b: &Expr, cx: Context) -> Res<Value> {
        Ok(match op {
            Op::Or => Value::Bool(self.truth(a, cx)? || self.truth(b, cx)?),
            Op::And => Value::Bool(self.truth(a, cx)? && self.truth(b, cx)?),
            Op::Add => Value::Number(self.number(a, cx)? + self.number(b, cx)?),
            Op::Sub => Value::Number(self.number(a, cx)? - self.number(b, cx)?),
            Op::Mul => Value::Number(self.number(a, cx)? * self.number(b, cx)?),
            Op::Div => Value::Number(self.number(a, cx)? / self.number(b, cx)?),
            Op::Mod => Value::Number(self.number(a, cx)? % self.number(b, cx)?),
            _ => Value::Bool(self.compare(op, &self.eval(a, cx)?, &self.eval(b, cx)?)),
        })
    }

    fn compare(&self, op: Op, a: &Value, b: &Value) -> bool {
        match (a, b) {
            (Value::Nodes(x), Value::Nodes(y)) => {
                let y: Vec<String> = y.items.iter().map(|i| self.string_value(*i)).collect();
                x.items.iter().any(|i| {
                    let x = self.string_value(*i);
                    y.iter().any(|y| compare_texts(op, &x, y))
                })
            }
            (Value::Nodes(_), Value::Bool(_)) | (Value::Bool(_), Value::Nodes(_)) => {
                compare_values(op, &to_bool(a), &to_bool(b))
            }
            (Value::Nodes(s), other) => s.items.iter().any(|i| {
                let v = Value::Text(self.string_value(*i));
                self.compare(op, &v, other)
            }),
            (other, Value::Nodes(s)) => s.items.iter().any(|i| {
                let v = Value::Text(self.string_value(*i));
                self.compare(op, other, &v)
            }),
            _ if matches!(op, Op::Eq | Op::Ne) => match (a, b) {
                (Value::Bool(_), _) | (_, Value::Bool(_)) => {
                    compare_values(op, &to_bool(a), &to_bool(b))
                }
                (Value::Text(x), Value::Text(y)) => compare_values(op, x, y),
                _ => compare_values(op, &self.to_number(a), &self.to_number(b)),
            },
            _ => compare_values(op, &self.to_number(a), &self.to_number(b)),
        }
    }

    fn call(&self, f: Func, args: &[Expr], cx: Context) -> Res<Value> {
        let text = |n: usize| self.text(&args[n], cx);
        // The argument or the context node.
        let target = || -> Res<Option<Item>> {
            match args.first() {
                None => Ok(Some(cx.item)),
                Some(a) => Ok(match self.eval(a, cx)? {
                    Value::Nodes(s) => self.first(&s),
                    _ => None,
                }),
            }
        };
        let subject = || match args.first() {
            None => Ok(self.string_value(cx.item)),
            Some(a) => self.text(a, cx),
        };
        Ok(match f {
            Func::Last => Value::Number(cx.size as f64),
            Func::Position => Value::Number(cx.position as f64),
            Func::Count => Value::Number(self.nodes(&args[0], cx)?.items.len() as f64),
            Func::Id => self.by_ids(match self.eval(&args[0], cx)? {
                Value::Nodes(s) => s.items.iter().fold(String::new(), |mut l, i| {
                    l.push_str(&self.string_value(*i));
                    l.push(' ');
                    l
                }),
                v => self.to_text(v),
            }),
            Func::LocalName => {
                Value::Text(target()?.map_or_else(String::new, |i| self.local_name(i)))
            }
            Func::NamespaceUri => {
                Value::Text(target()?.map_or("", |i| self.namespace(i)).to_owned())
            }
            Func::Name => Value::Text(target()?.map_or_else(String::new, |i| self.name(i))),
            Func::Str => Value::Text(subject()?),
            Func::Concat => {
                let mut out = String::new();
                for n in 0..args.len() {
                    out.push_str(&text(n)?);
                }
                Value::Text(out)
            }
            Func::StartsWith => Value::Bool(text(0)?.starts_with(&text(1)?)),
            Func::Contains => Value::Bool(text(0)?.contains(&text(1)?)),
            Func::SubstringBefore => {
                let (s, t) = (text(0)?, text(1)?);
                Value::Text(s.split_once(&t).map_or("", |(a, _)| a).to_owned())
            }
            Func::SubstringAfter => {
                let (s, t) = (text(0)?, text(1)?);
                Value::Text(s.split_once(&t).map_or("", |(_, b)| b).to_owned())
            }
            Func::Substring => {
                let start = round(self.number(&args[1], cx)?);
                let len = match args.get(2) {
                    Some(l) => round(self.number(l, cx)?),
                    None => f64::INFINITY,
                };
                Value::Text(substring(&text(0)?, start, len))
            }
            Func::StringLength => Value::Number(subject()?.encode_utf16().count() as f64),
            Func::NormalizeSpace => {
                let s = subject()?;
                let words: Vec<&str> = s.split(is_space).filter(|w| !w.is_empty()).collect();
                Value::Text(words.join(" "))
            }
            Func::Translate => {
                let (from, to) = (text(1)?, text(2)?);
                let to: Vec<char> = to.chars().collect();
                let map = |c: char| match from.chars().position(|f| f == c) {
                    Some(i) => to.get(i).copied(),
                    None => Some(c),
                };
                Value::Text(text(0)?.chars().filter_map(map).collect())
            }
            Func::Boolean => Value::Bool(self.truth(&args[0], cx)?),
            Func::Not => Value::Bool(!self.truth(&args[0], cx)?),
            Func::True => Value::Bool(true),
            Func::False => Value::Bool(false),
            Func::Lang => Value::Bool(self.lang(&text(0)?, cx.item)),
            Func::Number => Value::Number(match args.first() {
                Some(a) => self.number(a, cx)?,
                None => parse_number(&self.string_value(cx.item)),
            }),
            Func::Sum => Value::Number(match self.eval(&args[0], cx)? {
                Value::Nodes(s) => {
                    s
                    .items
                    .iter()
                    .map(|i| parse_number(&self.string_value(*i)))
                    .sum::<f64>()
                    // (An empty float sum is -0.)
                    + 0.0
                }
                _ => 0.0,
            }),
            Func::Floor => Value::Number(self.number(&args[0], cx)?.floor()),
            Func::Ceiling => Value::Number(self.number(&args[0], cx)?.ceil()),
            Func::Round => Value::Number(round(self.number(&args[0], cx)?)),
        })
    }

    fn name(&self, i: Item) -> String {
        if let Some(a) = self.attribute(i) {
            return a.name.clone();
        }
        match self.instruction(i.node) {
            Some(t) => t.to_owned(),
            None => match self.doc.element(i.node) {
                Some(e) if !e.name.starts_with('#') => self.doc.qualified_name(i.node).into_owned(),
                _ => String::new(),
            },
        }
    }

    fn local_name(&self, i: Item) -> String {
        match (self.attribute(i), self.doc.element(i.node)) {
            (Some(a), _) if self.namespace(i).is_empty() => a.name.clone(),
            (Some(a), _) => split_name(&a.name).1.to_owned(),
            (None, Some(e)) if !e.name.starts_with('#') => e.name.clone(),
            _ => self.name(i),
        }
    }

    fn namespace(&self, i: Item) -> &'d str {
        if let Some(a) = self.attribute(i) {
            return self.doc.attribute_namespace(i.node, &a.name);
        }
        match self.doc.element(i.node) {
            Some(e) if !e.name.starts_with('#') => self.doc.namespace_uri(e.namespace),
            _ => "",
        }
    }

    fn by_ids(&self, list: String) -> Value {
        let mut items = Vec::new();
        for id in list.split(is_space).filter(|w| !w.is_empty()) {
            let mut walk = Walk::below(self.doc, self.top);
            while let Some(n) = walk.next() {
                if self.doc.element(n).is_some_and(|e| e.id() == Some(id)) {
                    if !items.contains(&Item::node(n)) {
                        items.push(Item::node(n));
                    }
                    break;
                }
            }
        }
        Value::Nodes(NodeSet {
            sorted: items.len() <= 1,
            items,
        })
    }

    fn lang(&self, wanted: &str, i: Item) -> bool {
        let mut next = Some(i.node);
        while let Some(n) = next {
            let value = self.doc.element(n).and_then(|e| {
                e.attrs.iter().find(|a| {
                    a.name == "xml:lang" && self.doc.attribute_namespace(n, &a.name) == XML_NS
                })
            });
            if let Some(a) = value {
                let v = a.value.as_str();
                return v.is_char_boundary(wanted.len())
                    && v[..wanted.len()].eq_ignore_ascii_case(wanted)
                    && matches!(v.as_bytes().get(wanted.len()), None | Some(b'-'));
            }
            next = parent(self.doc, Item::node(n));
        }
        false
    }
}

/// A `<template>`'s children are its content, another tree to script.
fn hides_children(doc: &Document, n: NodeId) -> bool {
    doc.element(n).is_some_and(|e| e.is("template"))
}

fn parent(doc: &Document, i: Item) -> Option<NodeId> {
    if i.attr.is_some() {
        return Some(i.node);
    }
    if doc.is_shadow_root(i.node) {
        return None;
    }
    doc.node(i.node)
        .parent()
        .filter(|&p| !hides_children(doc, p))
}

/// Nodes after `at` in document order inside `top`.
struct Walk<'d> {
    doc: &'d Document,
    top: NodeId,
    at: Option<NodeId>,
    /// Do not enter `at` itself.
    skip: bool,
}

impl<'d> Walk<'d> {
    fn below(doc: &'d Document, top: NodeId) -> Walk<'d> {
        Walk {
            doc,
            top,
            at: Some(top),
            skip: false,
        }
    }

    fn next(&mut self) -> Option<NodeId> {
        let doc = self.doc;
        let mut n = self.at?;
        let enter = !std::mem::take(&mut self.skip) && !hides_children(doc, n);
        self.at = doc.node(n).first_child().filter(|_| enter).or_else(|| {
            loop {
                if n == self.top {
                    return None;
                }
                if let Some(s) = doc.node(n).next_sibling() {
                    return Some(s);
                }
                n = doc.node(n).parent()?;
            }
        });
        self.at
    }
}

pub(crate) fn to_bool(v: &Value) -> bool {
    match v {
        Value::Number(n) => *n != 0.0 && !n.is_nan(),
        Value::Text(s) => !s.is_empty(),
        Value::Bool(b) => *b,
        Value::Nodes(s) => !s.items.is_empty(),
    }
}

fn compare_values<T: PartialOrd + ?Sized>(op: Op, a: &T, b: &T) -> bool {
    match op {
        Op::Eq => a == b,
        Op::Ne => a != b,
        Op::Lt => a < b,
        Op::Le => a <= b,
        Op::Gt => a > b,
        _ => a >= b,
    }
}

fn compare_texts(op: Op, a: &str, b: &str) -> bool {
    if matches!(op, Op::Eq | Op::Ne) {
        compare_values(op, a, b)
    } else {
        compare_values(op, &parse_number(a), &parse_number(b))
    }
}

fn parse_number(s: &str) -> f64 {
    let s = s.trim_matches(is_space);
    if s.contains(|c: char| !c.is_ascii_digit() && c != '.' && c != '-') {
        return f64::NAN;
    }
    s.parse().unwrap_or(f64::NAN)
}

/// Six significant digits, half rounded up, as JavaScript's `toPrecision(6)`
/// without the trailing zeros of a fraction.
fn format_number(n: f64) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    if n.is_infinite() {
        return if n > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if n == 0.0 {
        return "0".into();
    }
    // Enough digits to see an exact tie.
    let exact = format!("{:.60e}", n.abs());
    let (mantissa, exponent) = exact.split_once('e').unwrap_or((&exact, "0"));
    let mut exponent: i32 = exponent.parse().unwrap_or(0);
    let digits: Vec<u8> = mantissa.bytes().filter(u8::is_ascii_digit).collect();
    let mut value = digits[..6]
        .iter()
        .fold(0u32, |v, d| v * 10 + u32::from(d - b'0'));
    if digits[6] >= b'5' {
        value += 1;
        if value == 1_000_000 {
            value = 100_000;
            exponent += 1;
        }
    }
    let digits = value.to_string();
    let sign = if n < 0.0 { "-" } else { "" };
    if !(-6..6).contains(&exponent) {
        return format!("{sign}{}.{}e{exponent:+}", &digits[..1], &digits[1..]);
    }
    let plain = if exponent < 0 {
        format!("0.{}{digits}", "0".repeat((-exponent - 1) as usize))
    } else {
        let point = exponent as usize + 1;
        format!("{}.{}", &digits[..point], &digits[point..])
    };
    let plain = plain.trim_end_matches('0').trim_end_matches('.');
    format!("{sign}{plain}")
}

fn round(n: f64) -> f64 {
    if !n.is_finite() {
        n
    } else if n.is_sign_negative() && n >= -0.5 {
        -0.0
    } else {
        (n + 0.5).floor()
    }
}

/// `start` and `len` are rounded; positions count UTF-16 units from 1.
fn substring(s: &str, start: f64, len: f64) -> String {
    let end = start + len;
    if end.is_nan() {
        return String::new();
    }
    let mut position = 1.0;
    let units: Vec<u16> = s
        .encode_utf16()
        .filter(|_| {
            let keep = position >= start && position < end;
            position += 1.0;
            keep
        })
        .collect();
    String::from_utf16_lossy(&units)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_print_like_blink() {
        for (n, s) in [
            (0.1, "0.1"),
            (1.0 / 3.0, "0.333333"),
            (999_999.0, "999999"),
            (1_234_567.0, "1.23457e+6"),
            (1e21, "1.00000e+21"),
            (1e-7, "1.00000e-7"),
            (0.000_001, "0.000001"),
            (100_000.5, "100001"),
            (999_999.5, "1.00000e+6"),
            (-1.5, "-1.5"),
            (-0.0, "0"),
        ] {
            assert_eq!(format_number(n), s, "{n}");
        }
    }

    #[test]
    fn long_and_deep_expressions_end() {
        let sum = vec!["1"; 900].join("+");
        assert!(compile(&sum).is_ok());
        let sum = vec!["1"; 5000].join("+");
        assert_eq!(compile(&sum).err(), Some(Error::Syntax));
        let deep = format!("{}1{}", "(".repeat(5000), ")".repeat(5000));
        assert_eq!(compile(&deep).err(), Some(Error::Syntax));
        // Signs fold instead of nesting.
        assert!(compile(&format!("{}1", "-".repeat(5000))).is_ok());
    }
}
