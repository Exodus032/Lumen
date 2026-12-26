//! The operator dictionary of MathML Core: the space around an operator and
//! how it grows, by its text and its form.

/// Where an operator stands among its siblings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Form {
    Prefix,
    Infix,
    Postfix,
}

/// The properties of an operator; the spaces in 1/18 em.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Operator {
    pub before: u8,
    pub after: u8,
    pub stretchy: bool,
    pub symmetric: bool,
    pub large: bool,
    pub movable_limits: bool,
}

impl Operator {
    const fn spaced(before: u8, after: u8) -> Operator {
        Operator {
            before,
            after,
            stretchy: false,
            symmetric: false,
            large: false,
            movable_limits: false,
        }
    }

    const fn stretchy(mut self) -> Operator {
        self.stretchy = true;
        self
    }

    const fn symmetric(mut self) -> Operator {
        self.symmetric = true;
        self
    }

    const fn large(mut self, movable_limits: bool) -> Operator {
        self.symmetric = true;
        self.large = true;
        self.movable_limits = movable_limits;
        self
    }
}

const OTHER: Operator = Operator::spaced(5, 5);

/// Operators that grow sideways, not down.
pub(crate) fn is_horizontal(c: char) -> bool {
    matches!(c,
        '^' | '_' | '~' | '¯' | '´' | '¨' | '¸' | 'ˆ' | 'ˇ' | 'ˉ' | 'ˊ' | 'ˋ' | 'ˍ' | '˘' | '˙'
        | '˚' | '˜' | '˝' | '˷' | '\u{302}' | '\u{311}' | '‾' | '\u{203f}' | '\u{2040}' | '\u{20d0}'..='\u{20d1}'
        | '\u{20d6}'..='\u{20d7}' | '\u{20e1}' | '←' | '→' | '↔' | '↚'..='↞' | '↠' | '↢'..='↤' | '↦'
        | '↩'..='↮' | '↼' | '↽' | '⇀' | '⇁' | '⇄' | '⇆' | '⇇' | '⇉' | '⇋'..='⇐' | '⇒' | '⇔'
        | '⇚'..='⇝' | '⇠' | '⇢' | '⇤' | '⇥' | '⇦' | '⇨' | '⇰' | '⇴' | '⇶'..='⇿' | '─' | '⎴'..='⎶'
        | '⏜'..='⏡' | '⟵'..='⟿' | '⤂'..='⤇' | '⤌'..='⤐' | '⬄' | '⬅' | '⮕')
}

fn prefix(c: char) -> Option<Operator> {
    let none = Operator::spaced(0, 0);
    Some(match c {
        '(' | '[' | '{' | '|' | '‖' | '⌈' | '⌊' | '❲' | '⟦' | '⟨' | '⟪' | '⟬' | '⟮' | '⦀' | '⦃'
        | '⦅' | '⦇' | '⦉' | '⦋' | '⦍' | '⦏' | '⦑' | '⦓' | '⦕' | '⦗' | '⧼' => {
            none.stretchy().symmetric()
        }
        '∫'..='∳' | '⨋'..='⨜' => Operator::spaced(3, 3).large(false),
        '∏'..='∑' | '⋀'..='⋃' | '⨀'..='⨊' | '⨝' | '⨞' | '⫼' | '⫿' => {
            Operator::spaced(3, 3).large(true)
        }
        'ⅅ' | 'ⅆ' | '∂' | '√' | '∛' | '∜' => Operator::spaced(3, 0),
        '!'
        | '+'
        | '-'
        | '¬'
        | '±'
        | '‘'
        | '“'
        | '∀'
        | '∁'
        | '∃'
        | '∄'
        | '∇'
        | '−'
        | '∓'
        | '∟'..='∢'
        | '∴'
        | '∵'
        | '∼'
        | '⊾'
        | '⊿'
        | '⌐'
        | '⌙'
        | '⟀'
        | '⦛'..='⦯'
        | '⫬'
        | '⫭' => none,
        _ => return None,
    })
}

fn postfix(c: char) -> Option<Operator> {
    let none = Operator::spaced(0, 0);
    Some(match c {
        ')' | ']' | '}' | '|' | '‖' | '⌉' | '⌋' | '❳' | '⟧' | '⟩' | '⟫' | '⟭' | '⟯' | '⦀' | '⦄'
        | '⦆' | '⦈' | '⦊' | '⦌' | '⦎' | '⦐' | '⦒' | '⦔' | '⦖' | '⦘' | '⧽' => {
            none.stretchy().symmetric()
        }
        '^'
        | '_'
        | '~'
        | '¯'
        | 'ˆ'
        | 'ˇ'
        | 'ˉ'
        | 'ˍ'
        | '˜'
        | '˷'
        | '\u{302}'
        | '‾'
        | '⌢'
        | '⌣'
        | '⎴'..='⎶'
        | '⏜'..='⏡'
        | '\u{20d0}'..='\u{20ef}' => none.stretchy(),
        '!'
        | '"'
        | '%'
        | '&'
        | '\''
        | '`'
        | '¨'
        | '°'
        | '²'
        | '³'
        | '´'
        | '¸'
        | '¹'
        | 'ˊ'
        | 'ˋ'
        | '˘'..='˛'
        | '˝'
        | '\u{311}'
        | '’'..='‟'
        | '′'..='‷'
        | '⁗' => none,
        _ => return None,
    })
}

fn infix(c: char) -> Option<Operator> {
    Some(match c {
        '\u{2061}'..='\u{2064}' | '\\' | '_' => Operator::spaced(0, 0),
        ',' | ';' => Operator::spaced(0, 3),
        ':' => Operator::spaced(0, 3),
        '←'..='↙'
        | '↚'..='↮'
        | '↰'..='↵'
        | '↼'..='⇕'
        | '⇚'..='⇿'
        | '⟰'
        | '⟱'
        | '⟵'..='⟿'
        | '⤀'..='⤐'
        | '⬄'..='⬇' => OTHER.stretchy(),
        '+'
        | '-'
        | '±'
        | '÷'
        | '·'
        | '×'
        | '†'
        | '‡'
        | '•'
        | '⁄'
        | '∓'
        | '∔'
        | '−'
        | '∖'
        | '∧'..='∪'
        | '∸'
        | '≀'
        | '⊌'..='⊞'
        | '⊟'..='⊡'
        | '⊺'..='⊽'
        | '⋄'
        | '⋆'
        | '⋇'
        | '⋉'..='⋌'
        | '⋎'
        | '⋏'
        | '⋒'
        | '⋓'
        | '⨿'
        | '⨢'..='⨾'
        | '⩀'..='⩝'
        | '⦁'
        | '⦂' => Operator::spaced(4, 4),
        '*' | '.' | '/' | '@' | '∗'..='∙' | '⋅' | '%' => Operator::spaced(3, 3),
        _ => return None,
    })
}

/// The entry of the operator `text` in `form`; else of its other forms, and
/// for what is not listed the ordinary spaces.
pub(crate) fn operator(text: &str, form: Form) -> Operator {
    let mut chars = text.chars();
    let (Some(c), rest) = (chars.next(), chars.next()) else {
        return OTHER;
    };
    if rest.is_some() {
        return match (text, form) {
            ("||" | "|||", Form::Prefix | Form::Postfix) => Operator::spaced(0, 0),
            ("!!" | "++" | "--", Form::Postfix) => Operator::spaced(0, 0),
            ("&&" | "||", _) => Operator::spaced(4, 4),
            _ => OTHER,
        };
    }
    let by = |form| match form {
        Form::Prefix => prefix(c),
        Form::Infix => infix(c),
        Form::Postfix => postfix(c),
    };
    if form == Form::Infix && matches!(c, '|' | '‖') {
        // (`a | b`: a relation that grows with what is around it.)
        return OTHER.stretchy().symmetric();
    }
    by(form)
        .or_else(|| by(Form::Infix))
        .or_else(|| by(Form::Postfix))
        .or_else(|| by(Form::Prefix))
        .unwrap_or(OTHER)
}

/// A single letter of an `<mi>`: it is slanted (the `math-auto` table of CSS
/// Text).
pub(crate) fn italic(c: char) -> char {
    let at = |base: u32, first: char| char::from_u32(base + c as u32 - first as u32);
    let found = match c {
        'h' => Some('ℎ'),
        'A'..='Z' => at(0x1d434, 'A'),
        'a'..='z' => at(0x1d44e, 'a'),
        'ı' => Some('\u{1d6a4}'),
        'ȷ' => Some('\u{1d6a5}'),
        'ϴ' => Some('\u{1d6f3}'),
        'Α'..='Ω' if c != '\u{3a2}' => at(0x1d6e2, 'Α'),
        '∇' => Some('\u{1d6fb}'),
        'α'..='ω' => at(0x1d6fc, 'α'),
        '∂' => Some('\u{1d715}'),
        'ϵ' => Some('\u{1d716}'),
        'ϑ' => Some('\u{1d717}'),
        'ϰ' => Some('\u{1d718}'),
        'ϕ' => Some('\u{1d719}'),
        'ϱ' => Some('\u{1d71a}'),
        'ϖ' => Some('\u{1d71b}'),
        _ => None,
    };
    found.unwrap_or(c)
}
