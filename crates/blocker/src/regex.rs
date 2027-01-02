//! Regular expressions of filter rules, over bytes: what JavaScript's have
//! but for back references, look-behind and Unicode classes. Every pair of
//! instruction and place is tried once, so no expression takes longer than
//! their product.

/// Most instructions of one expression.
const LARGEST: usize = 8192;
/// Most pairs tried (one bit each).
const MOST_STATES: usize = 1 << 25;
const DEEPEST: usize = 32;

#[derive(Clone, Debug)]
enum Node {
    Byte(u8),
    /// One of these bytes.
    Set(Box<[u64; 4]>),
    Seq(Vec<Node>),
    Or(Vec<Node>),
    Repeat(Box<Node>, u32, Option<u32>),
    Start,
    End,
    /// `\b`, or not.
    Edge(bool),
    /// `(?=…)`, or not.
    Ahead(Box<Node>, bool),
}

#[derive(Clone, Debug)]
enum Step {
    Byte(u8),
    Set(Box<[u64; 4]>),
    Split(u32, u32),
    Jump(u32),
    Start,
    End,
    Edge(bool),
    /// The expression up to this step has (not) to match here.
    Ahead(bool, u32),
    Done,
}

#[derive(Clone, Debug)]
pub struct Regex {
    steps: Vec<Step>,
    /// Only at the beginning.
    anchored: bool,
    nodes: Node,
}

struct Parser<'a> {
    text: &'a [u8],
    at: usize,
    fold: bool,
    depth: usize,
}

fn bit(set: &mut [u64; 4], b: u8) {
    set[usize::from(b >> 6)] |= 1 << (b & 63);
}

fn has(set: &[u64; 4], b: u8) -> bool {
    set[usize::from(b >> 6)] & (1 << (b & 63)) != 0
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// The bytes of `c`.
fn literal(c: char) -> Node {
    let mut buffer = [0; 4];
    let bytes = c.encode_utf8(&mut buffer).bytes();
    Node::Seq(bytes.map(Node::Byte).collect())
}

/// The set `\c` stands for.
fn class(c: u8) -> Option<[u64; 4]> {
    let mut set = [0; 4];
    let test: fn(u8) -> bool = match c.to_ascii_lowercase() {
        b'd' => |b| b.is_ascii_digit(),
        b'w' => is_word,
        b's' => |b| b.is_ascii_whitespace() || b == 0x0b,
        _ => return None,
    };
    for b in 0..=255u8 {
        if test(b) != c.is_ascii_uppercase() {
            bit(&mut set, b);
        }
    }
    Some(set)
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.get(self.at).copied()
    }

    fn eat(&mut self, b: u8) -> bool {
        let there = self.peek() == Some(b);
        self.at += usize::from(there);
        there
    }

    fn byte(&self, b: u8) -> Node {
        if self.fold && b.is_ascii_alphabetic() {
            let mut set = [0; 4];
            bit(&mut set, b.to_ascii_lowercase());
            bit(&mut set, b.to_ascii_uppercase());
            return Node::Set(Box::new(set));
        }
        Node::Byte(b)
    }

    fn either(&mut self) -> Option<Node> {
        self.depth += 1;
        if self.depth > DEEPEST {
            return None;
        }
        let mut ways = vec![self.sequence()?];
        while self.eat(b'|') {
            ways.push(self.sequence()?);
        }
        self.depth -= 1;
        Some(match ways.len() {
            1 => ways.remove(0),
            _ => Node::Or(ways),
        })
    }

    fn sequence(&mut self) -> Option<Node> {
        let mut nodes = Vec::new();
        while let Some(b) = self.peek() {
            if matches!(b, b'|' | b')') {
                break;
            }
            self.at += 1;
            let node = match b {
                b'^' => Node::Start,
                b'$' => Node::End,
                b'.' => {
                    let mut set = [!0; 4];
                    for b in *b"\n\r" {
                        set[0] &= !(1 << b);
                    }
                    Node::Set(Box::new(set))
                }
                b'[' => self.brackets()?,
                b'(' => {
                    let node = if self.eat(b'?') {
                        match self.peek()? {
                            b':' => {
                                self.at += 1;
                                self.either()?
                            }
                            way @ (b'=' | b'!') => {
                                self.at += 1;
                                Node::Ahead(Box::new(self.either()?), way == b'=')
                            }
                            _ => return None,
                        }
                    } else {
                        self.either()?
                    };
                    if !self.eat(b')') {
                        return None;
                    }
                    node
                }
                b'\\' => self.escape()?,
                b'*' | b'+' | b'?' => return None,
                b => self.byte(b),
            };
            nodes.push(self.repeated(node)?);
        }
        Some(Node::Seq(nodes))
    }

    fn escape(&mut self) -> Option<Node> {
        let b = self.peek()?;
        self.at += 1;
        if let Some(set) = class(b) {
            return Some(Node::Set(Box::new(set)));
        }
        Some(match b {
            b'b' => Node::Edge(true),
            b'B' => Node::Edge(false),
            // (References and Unicode.)
            b'u' => literal(self.code_point()?),
            b'1'..=b'9' | b'k' | b'p' | b'P' | b'c' => return None,
            b => self.byte(self.escaped(b)?),
        })
    }

    /// The character `\b` stands for; `\x` is not supported.
    fn escaped(&self, b: u8) -> Option<u8> {
        Some(match b {
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'f' => 0x0c,
            b'v' => 0x0b,
            b'0' => 0,
            b'x' | b'u' => return None,
            b => b,
        })
    }

    /// The next character in brackets; `Err` for a class like `\\d`.
    fn member(&mut self) -> Option<Result<char, [u64; 4]>> {
        let rest = std::str::from_utf8(&self.text[self.at..]).ok()?;
        let c = rest.chars().next()?;
        self.at += c.len_utf8();
        if c != '\\' {
            return Some(Ok(c));
        }
        let e = self.peek()?;
        self.at += 1;
        if let Some(set) = class(e) {
            return Some(Err(set));
        }
        Some(Ok(match e {
            b'b' => '\u{8}',
            b'u' => self.code_point()?,
            e => char::from(self.escaped(e)?),
        }))
    }

    /// The four digits after `\u`.
    fn code_point(&mut self) -> Option<char> {
        let digits = std::str::from_utf8(self.text.get(self.at..self.at + 4)?).ok()?;
        let c = u32::from_str_radix(digits, 16)
            .ok()
            .and_then(char::from_u32)?;
        self.at += 4;
        Some(c)
    }

    fn brackets(&mut self) -> Option<Node> {
        /// Most members that are not ASCII.
        const WIDE: u32 = 256;
        let not = self.eat(b'^');
        let mut set = [0; 4];
        let mut wide: Vec<Node> = Vec::new();
        while !self.eat(b']') {
            let first = match self.member()? {
                Ok(c) => c,
                Err(class) => {
                    for (to, from) in set.iter_mut().zip(class) {
                        *to |= from;
                    }
                    continue;
                }
            };
            let mut last = first;
            if self.peek() == Some(b'-') && self.text.get(self.at + 1).is_some_and(|&b| b != b']') {
                self.at += 1;
                last = self.member()?.ok()?;
            }
            if last < first || u32::from(last) - u32::from(first) > WIDE {
                return None;
            }
            for c in first..=last {
                let Ok(b) = u8::try_from(c)
                    .map_err(drop)
                    .and_then(|b| if b.is_ascii() { Ok(b) } else { Err(()) })
                else {
                    wide.push(literal(c));
                    continue;
                };
                bit(&mut set, b);
                if self.fold {
                    bit(&mut set, b.to_ascii_lowercase());
                    bit(&mut set, b.to_ascii_uppercase());
                }
            }
        }
        if not {
            set.iter_mut().for_each(|word| *word = !*word);
        }
        let set = Node::Set(Box::new(set));
        Some(match wide.len() {
            0 => set,
            // (Which bytes are none of them, no set can say.)
            _ if not => return None,
            n if n as u32 > WIDE => return None,
            _ => {
                wide.push(set);
                Node::Or(wide)
            }
        })
    }

    fn repeated(&mut self, node: Node) -> Option<Node> {
        let (least, most) = match self.peek() {
            Some(b'*') => (0, None),
            Some(b'+') => (1, None),
            Some(b'?') => (0, Some(1)),
            Some(b'{') => match self.counts() {
                Some(counts) => counts,
                // (A brace that counts nothing is a brace.)
                None => return Some(node),
            },
            _ => return Some(node),
        };
        self.at += 1;
        // Greedy or not finds the same places.
        self.eat(b'?');
        if matches!(self.peek(), Some(b'*' | b'+')) {
            return None;
        }
        Some(Node::Repeat(Box::new(node), least, most))
    }

    /// `{2}`, `{2,}`, `{2,3}`; leaves `at` at its last character.
    fn counts(&mut self) -> Option<(u32, Option<u32>)> {
        let rest = &self.text[self.at + 1..];
        let end = rest.iter().position(|&b| b == b'}')?;
        let inner = std::str::from_utf8(&rest[..end]).ok()?;
        let counts = match inner.split_once(',') {
            Some((a, "")) => (a.parse().ok()?, None),
            Some((a, b)) => (a.parse().ok()?, Some(b.parse().ok()?)),
            None => {
                let n = inner.parse().ok()?;
                (n, Some(n))
            }
        };
        self.at += end + 1;
        Some(counts)
    }
}

fn compile(node: &Node, out: &mut Vec<Step>) -> Option<()> {
    if out.len() > LARGEST {
        return None;
    }
    match node {
        Node::Byte(b) => out.push(Step::Byte(*b)),
        Node::Set(set) => out.push(Step::Set(set.clone())),
        Node::Start => out.push(Step::Start),
        Node::End => out.push(Step::End),
        Node::Edge(is) => out.push(Step::Edge(*is)),
        Node::Seq(nodes) => {
            for node in nodes {
                compile(node, out)?;
            }
        }
        Node::Or(ways) => {
            let mut ends = Vec::new();
            for (i, way) in ways.iter().enumerate() {
                if i + 1 == ways.len() {
                    compile(way, out)?;
                    break;
                }
                let split = out.len();
                out.push(Step::Done);
                compile(way, out)?;
                ends.push(out.len());
                out.push(Step::Done);
                out[split] = Step::Split(split as u32 + 1, out.len() as u32);
            }
            let end = out.len() as u32;
            for i in ends {
                out[i] = Step::Jump(end);
            }
        }
        Node::Repeat(node, least, most) => {
            if *least as usize > LARGEST {
                return None;
            }
            for _ in 0..*least {
                let before = out.len();
                compile(node, out)?;
                // (Nothing, again and again, could take for ever.)
                if out.len() == before {
                    break;
                }
            }
            match most {
                None => {
                    let split = out.len();
                    out.push(Step::Done);
                    compile(node, out)?;
                    out.push(Step::Jump(split as u32));
                    out[split] = Step::Split(split as u32 + 1, out.len() as u32);
                }
                Some(most) => {
                    let more = most.checked_sub(*least)?;
                    if more as usize > LARGEST {
                        return None;
                    }
                    let mut splits = Vec::new();
                    for _ in 0..more {
                        splits.push(out.len());
                        out.push(Step::Done);
                        compile(node, out)?;
                    }
                    let end = out.len() as u32;
                    for i in splits {
                        out[i] = Step::Split(i as u32 + 1, end);
                    }
                }
            }
        }
        Node::Ahead(node, is) => {
            let at = out.len();
            out.push(Step::Done);
            compile(node, out)?;
            out.push(Step::Done);
            out[at] = Step::Ahead(*is, out.len() as u32);
        }
    }
    Some(())
}

impl Regex {
    /// `fold`: letters match in either case.
    pub fn parse(source: &str, fold: bool) -> Option<Regex> {
        let mut parser = Parser {
            text: source.as_bytes(),
            at: 0,
            fold,
            depth: 0,
        };
        let nodes = parser.either()?;
        if parser.at != source.len() {
            return None;
        }
        let mut steps = Vec::new();
        compile(&nodes, &mut steps)?;
        steps.push(Step::Done);
        let anchored = matches!(&nodes, Node::Seq(n) if matches!(n.first(), Some(Node::Start)));
        (steps.len() <= LARGEST).then_some(Regex {
            steps,
            anchored,
            nodes,
        })
    }

    /// Whether it matches anywhere in `text`.
    pub fn is_match(&self, text: &[u8]) -> bool {
        let places = text.len() + 1;
        if self.steps.len().saturating_mul(places) > MOST_STATES {
            return false;
        }
        let mut seen = vec![0u64; (self.steps.len() * places).div_ceil(64)];
        let last = if self.anchored { 0 } else { text.len() };
        (0..=last).any(|at| self.run(0, at, text, &mut seen))
    }

    fn run(&self, step: u32, at: usize, text: &[u8], seen: &mut [u64]) -> bool {
        let places = text.len() + 1;
        let mut todo = vec![(step, at)];
        while let Some((mut pc, mut at)) = todo.pop() {
            loop {
                let state = pc as usize * places + at;
                if seen[state / 64] & (1 << (state % 64)) != 0 {
                    break;
                }
                seen[state / 64] |= 1 << (state % 64);
                let here = text.get(at).copied();
                let goes = match &self.steps[pc as usize] {
                    Step::Done => return true,
                    Step::Byte(b) => {
                        at += 1;
                        here == Some(*b)
                    }
                    Step::Set(set) => {
                        at += 1;
                        here.is_some_and(|b| has(set, b))
                    }
                    Step::Start => at == 0,
                    Step::End => at == text.len(),
                    Step::Edge(is) => {
                        let before = at > 0 && is_word(text[at - 1]);
                        (before != here.is_some_and(is_word)) == *is
                    }
                    Step::Split(a, b) => {
                        todo.push((*b, at));
                        pc = *a;
                        continue;
                    }
                    Step::Jump(to) => {
                        pc = *to;
                        continue;
                    }
                    Step::Ahead(is, after) => {
                        // (What it sees says nothing about the rest: another
                        // table.)
                        let mut own = vec![0u64; seen.len()];
                        if self.run(pc + 1, at, text, &mut own) != *is {
                            break;
                        }
                        pc = *after;
                        continue;
                    }
                };
                if !goes {
                    break;
                }
                pc += 1;
            }
        }
        false
    }

    /// Words (letters, digits, `%`) every text it matches has, each between
    /// other characters.
    pub(crate) fn words(&self) -> Vec<String> {
        let mut flat = Vec::new();
        flatten(&self.nodes, &mut flat);
        let mut words = Vec::new();
        let mut i = 0;
        while i < flat.len() {
            let begin = i;
            let mut word = String::new();
            while let Some(Part::Byte(b)) = flat.get(i)
                && is_token(*b)
            {
                word.push(char::from(*b));
                i += 1;
            }
            if word.is_empty() {
                i += 1;
                continue;
            }
            let other = |p: Option<&Part>| {
                matches!(p, Some(Part::Edge)) || matches!(p, Some(Part::Byte(b)) if !is_token(*b))
            };
            if other(begin.checked_sub(1).and_then(|i| flat.get(i))) && other(flat.get(i)) {
                words.push(word);
            }
        }
        words
    }
}

/// Whether `b` is part of a word of an address.
pub(crate) fn is_token(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'%'
}

enum Part {
    Byte(u8),
    /// The text begins or ends here.
    Edge,
    Unknown,
}

fn flatten(node: &Node, out: &mut Vec<Part>) {
    match node {
        Node::Byte(b) => out.push(Part::Byte(b.to_ascii_lowercase())),
        Node::Set(set) => {
            let mut members = (0..=255u8).filter(|&b| has(set, b));
            out.push(match (members.next(), members.next(), members.next()) {
                (Some(a), None, _) => Part::Byte(a),
                (Some(a), Some(b), None) if a.to_ascii_lowercase() == b => Part::Byte(b),
                _ => Part::Unknown,
            });
        }
        Node::Seq(nodes) => nodes.iter().for_each(|n| flatten(n, out)),
        Node::Start | Node::End => out.push(Part::Edge),
        Node::Edge(_) | Node::Ahead(..) => {}
        Node::Or(_) | Node::Repeat(..) => out.push(Part::Unknown),
    }
}
