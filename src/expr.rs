use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Null,
    Bool(bool),
    Num(String),
    Text(String),
    List(Vec<Expr>),
    Path(Vec<String>),
    Call(String, Vec<Expr>),
    Not(Box<Expr>),
    Bin(Op, Box<Expr>, Box<Expr>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    Has,
    Add,
    Sub,
    Mul,
    Div,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{msg} at {at}")]
pub struct ParseError {
    pub msg: String,
    pub at: usize,
}

pub(crate) const MAX_LEN: usize = 8192;
const MAX_DEPTH: usize = 48;

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Num(String),
    Text(String),
    Sym(&'static str),
    End,
}

const SYMS: [&str; 19] =
    ["||", "&&", "==", "!=", "<=", ">=", "<", ">", "!", "(", ")", "[", "]", ",", ".", "+", "-", "*", "/"];

fn lex(src: &str) -> Result<Vec<(Tok, usize)>, ParseError> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    'next: while i < b.len() {
        let c = b[i];
        let at = i;
        if c.is_ascii_whitespace() {
            i += 1;
        } else if c.is_ascii_alphabetic() || c == b'_' {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            out.push((Tok::Ident(src[at..i].into()), at));
        } else if c.is_ascii_digit() {
            let mut dot = false;
            while i < b.len()
                && (b[i].is_ascii_digit()
                    || b[i] == b'_'
                    || (b[i] == b'.' && !dot && b.get(i + 1).is_some_and(u8::is_ascii_digit)))
            {
                dot |= b[i] == b'.';
                i += 1;
            }
            out.push((Tok::Num(src[at..i].replace('_', "")), at));
        } else if c == b'"' || c == b'\'' {
            let mut text = String::new();
            let mut chars = src[i + 1..].char_indices();
            while let Some((k, ch)) = chars.next() {
                match ch {
                    '\\' => match chars.next() {
                        Some((_, 'n')) => text.push('\n'),
                        Some((_, 't')) => text.push('\t'),
                        Some((_, e @ ('\\' | '"' | '\''))) => text.push(e),
                        _ => return Err(ParseError { msg: "unknown escape in text".into(), at: i + 1 + k }),
                    },
                    q if q as u32 == c as u32 => {
                        out.push((Tok::Text(text), at));
                        i += k + 2;
                        continue 'next;
                    }
                    '\0' => return Err(ParseError { msg: "text holds a zero byte".into(), at: i + 1 + k }),
                    other => text.push(other),
                }
            }
            return Err(ParseError { msg: "text is not closed".into(), at });
        } else if let Some(s) = SYMS.iter().find(|s| src[i..].starts_with(**s)) {
            out.push((Tok::Sym(s), at));
            i += s.len();
        } else {
            return Err(ParseError { msg: "unexpected character".into(), at });
        }
    }
    out.push((Tok::End, src.len()));
    Ok(out)
}

struct Parser {
    toks: Vec<(Tok, usize)>,
    pos: usize,
    depth: usize,
}

pub fn parse(src: &str) -> Result<Expr, ParseError> {
    if src.len() > MAX_LEN {
        return Err(ParseError { msg: format!("longer than {MAX_LEN} bytes"), at: MAX_LEN });
    }
    let mut p = Parser { toks: lex(src)?, pos: 0, depth: 0 };
    let e = p.binary(0)?;
    match p.peek() {
        Tok::End => Ok(e),
        _ => Err(p.err("unexpected input")),
    }
}

impl Parser {
    fn peek(&self) -> &Tok {
        &self.toks[self.pos].0
    }
    fn err(&self, msg: &str) -> ParseError {
        ParseError { msg: msg.into(), at: self.toks[self.pos].1 }
    }
    fn eat(&mut self, s: &str) -> bool {
        let hit = matches!(self.peek(), Tok::Sym(x) if *x == s);
        self.pos += usize::from(hit);
        hit
    }
    fn want(&mut self, s: &str) -> Result<(), ParseError> {
        if self.eat(s) { Ok(()) } else { Err(self.err(&format!("expected {s}"))) }
    }
    fn op(&self) -> Option<(Op, u8)> {
        Some(match self.peek() {
            Tok::Sym("||") => (Op::Or, 1),
            Tok::Sym("&&") => (Op::And, 2),
            Tok::Sym("==") => (Op::Eq, 3),
            Tok::Sym("!=") => (Op::Ne, 3),
            Tok::Sym("<") => (Op::Lt, 3),
            Tok::Sym("<=") => (Op::Le, 3),
            Tok::Sym(">") => (Op::Gt, 3),
            Tok::Sym(">=") => (Op::Ge, 3),
            Tok::Ident(w) if w == "in" => (Op::In, 3),
            Tok::Ident(w) if w == "has" => (Op::Has, 3),
            Tok::Sym("+") => (Op::Add, 4),
            Tok::Sym("-") => (Op::Sub, 4),
            Tok::Sym("*") => (Op::Mul, 5),
            Tok::Sym("/") => (Op::Div, 5),
            _ => return None,
        })
    }
    fn binary(&mut self, min: u8) -> Result<Expr, ParseError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(self.err("nested too deep"));
        }
        let mut left = self.unary()?;
        let mut length = 0;
        while let Some((op, power)) = self.op() {
            if power <= min {
                break;
            }
            length += 1;
            if length > 200 {
                return Err(self.err("too many conditions"));
            }
            self.pos += 1;
            let right = self.binary(power)?;
            if power == 3 && self.op().is_some_and(|(_, p)| p == 3) {
                return Err(self.err("comparisons cannot be chained"));
            }
            left = Expr::Bin(op, Box::new(left), Box::new(right));
        }
        self.depth -= 1;
        Ok(left)
    }
    fn unary(&mut self) -> Result<Expr, ParseError> {
        if self.eat("!") {
            self.depth += 1;
            if self.depth > MAX_DEPTH {
                return Err(self.err("nested too deep"));
            }
            let e = self.unary()?;
            self.depth -= 1;
            return Ok(Expr::Not(Box::new(e)));
        }
        if self.eat("-") {
            return match self.toks[self.pos].0.clone() {
                Tok::Num(n) => {
                    self.pos += 1;
                    Ok(Expr::Num(format!("-{n}")))
                }
                _ => Err(self.err("expected a number after -")),
            };
        }
        self.atom()
    }
    fn atom(&mut self) -> Result<Expr, ParseError> {
        let tok = self.peek().clone();
        match tok {
            Tok::Num(n) => {
                self.pos += 1;
                Ok(Expr::Num(n))
            }
            Tok::Text(t) => {
                self.pos += 1;
                Ok(Expr::Text(t))
            }
            Tok::Sym("(") => {
                self.pos += 1;
                let e = self.binary(0)?;
                self.want(")")?;
                Ok(e)
            }
            Tok::Sym("[") => {
                self.pos += 1;
                Ok(Expr::List(self.args("]")?))
            }
            Tok::Ident(w) => {
                self.pos += 1;
                match w.as_str() {
                    "true" => return Ok(Expr::Bool(true)),
                    "false" => return Ok(Expr::Bool(false)),
                    "null" => return Ok(Expr::Null),
                    "in" | "has" => {
                        self.pos -= 1;
                        return Err(self.err("expected a value"));
                    }
                    _ => {}
                }
                let mut path = vec![w];
                while self.eat(".") {
                    match self.peek().clone() {
                        Tok::Ident(w) => {
                            self.pos += 1;
                            path.push(w);
                        }
                        _ => return Err(self.err("expected a name after .")),
                    }
                }
                if self.eat("(") {
                    return Ok(Expr::Call(path.join("."), self.args(")")?));
                }
                Ok(Expr::Path(path))
            }
            _ => Err(self.err("expected a value")),
        }
    }
    fn args(&mut self, close: &str) -> Result<Vec<Expr>, ParseError> {
        let mut out = Vec::new();
        if self.eat(close) {
            return Ok(out);
        }
        loop {
            out.push(self.binary(0)?);
            if self.eat(close) {
                return Ok(out);
            }
            self.want(",")?;
        }
    }
}

impl Expr {
    pub fn mentions(&self, root: &str) -> bool {
        match self {
            Expr::Path(p) => p[0] == root,
            Expr::List(l) | Expr::Call(_, l) => l.iter().any(|e| e.mentions(root)),
            Expr::Not(e) => e.mentions(root),
            Expr::Bin(_, a, b) => a.mentions(root) || b.mentions(root),
            _ => false,
        }
    }

    /// Names of the fields of `record` it reads.
    pub fn reads(&self) -> std::collections::BTreeSet<String> {
        let mut out = std::collections::BTreeSet::new();
        self.walk(&mut |e| {
            if let Expr::Path(p) = e
                && let [root, name, ..] = p.as_slice()
                && root == "record"
            {
                out.insert(name.clone());
            }
        });
        out
    }

    /// The strongest condition without `root` that is true whenever `self` can be true.
    pub fn without(&self, root: &str) -> Expr {
        self.loosen(root, true)
    }

    fn loosen(&self, root: &str, value: bool) -> Expr {
        if !self.mentions(root) {
            return self.clone();
        }
        match self {
            Expr::Not(e) => Expr::Not(Box::new(e.loosen(root, !value))),
            Expr::Bin(op @ (Op::And | Op::Or), a, b) => {
                Expr::Bin(*op, Box::new(a.loosen(root, value)), Box::new(b.loosen(root, value)))
            }
            _ => Expr::Bool(value),
        }
    }

    pub fn walk(&self, f: &mut impl FnMut(&Expr)) {
        f(self);
        match self {
            Expr::List(l) | Expr::Call(_, l) => l.iter().for_each(|e| e.walk(f)),
            Expr::Not(e) => e.walk(f),
            Expr::Bin(_, a, b) => {
                a.walk(f);
                b.walk(f);
            }
            _ => {}
        }
    }
}

impl fmt::Display for Op {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Op::Or => "||",
            Op::And => "&&",
            Op::Eq => "==",
            Op::Ne => "!=",
            Op::Lt => "<",
            Op::Le => "<=",
            Op::Gt => ">",
            Op::Ge => ">=",
            Op::In => "in",
            Op::Has => "has",
            Op::Add => "+",
            Op::Sub => "-",
            Op::Mul => "*",
            Op::Div => "/",
        })
    }
}

impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let list = |f: &mut fmt::Formatter<'_>, l: &[Expr]| {
            l.iter().enumerate().try_for_each(|(k, e)| write!(f, "{}{e}", if k > 0 { ", " } else { "" }))
        };
        match self {
            Expr::Null => f.write_str("null"),
            Expr::Bool(b) => write!(f, "{b}"),
            Expr::Num(n) => f.write_str(n),
            Expr::Text(t) => {
                let t = t.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\t', "\\t");
                write!(f, "\"{t}\"")
            }
            Expr::List(l) => {
                f.write_str("[")?;
                list(f, l)?;
                f.write_str("]")
            }
            Expr::Path(p) => f.write_str(&p.join(".")),
            Expr::Call(n, a) => {
                write!(f, "{n}(")?;
                list(f, a)?;
                f.write_str(")")
            }
            Expr::Not(e) if matches!(**e, Expr::Bin(..)) => write!(f, "!({e})"),
            Expr::Not(e) => write!(f, "!{e}"),
            Expr::Bin(op, a, b) => {
                let part = |f: &mut fmt::Formatter<'_>, e: &Expr| match e {
                    Expr::Bin(o, ..) if o != op || !matches!(op, Op::And | Op::Or) => {
                        if *op == Op::Or && *o == Op::And
                            || matches!(op, Op::And | Op::Or) && !matches!(o, Op::And | Op::Or)
                        {
                            write!(f, "{e}")
                        } else {
                            write!(f, "({e})")
                        }
                    }
                    e => write!(f, "{e}"),
                };
                part(f, a)?;
                write!(f, " {op} ")?;
                part(f, b)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(s: &str) -> Expr {
        Expr::Path(s.split('.').map(Into::into).collect())
    }

    #[test]
    fn and_binds_tighter_than_or() {
        let e = parse("a == 1 || b == 2 && !c").unwrap();
        let Expr::Bin(Op::Or, _, right) = e else { panic!("{e:?}") };
        assert!(matches!(*right, Expr::Bin(Op::And, _, _)));
    }

    #[test]
    fn subtraction_goes_left_to_right() {
        let e = parse("a - b - c").unwrap();
        let Expr::Bin(Op::Sub, left, right) = e else { panic!() };
        assert_eq!(*right, path("c"));
        assert!(matches!(*left, Expr::Bin(Op::Sub, _, _)));
    }

    #[test]
    fn calls_lists_and_escapes() {
        assert_eq!(
            parse(r#"auth.sudo("10m")"#).unwrap(),
            Expr::Call("auth.sudo".into(), vec![Expr::Text("10m".into())])
        );
        assert_eq!(
            parse(r#"x in ["a\"b", 'c', -1.50]"#).unwrap(),
            Expr::Bin(
                Op::In,
                Box::new(path("x")),
                Box::new(Expr::List(vec![
                    Expr::Text("a\"b".into()),
                    Expr::Text("c".into()),
                    Expr::Num("-1.50".into())
                ]))
            )
        );
    }

    #[test]
    fn bad_input_is_an_error_with_a_place() {
        for (src, at) in [("a ==", 4), ("a b", 2), ("\"x", 0), ("a == b == c", 7), ("a.", 2), ("(a", 2), ("a ; b", 2)] {
            assert_eq!(parse(src).unwrap_err().at, at, "{src}");
        }
        assert!(parse(&"(".repeat(500)).is_err());
        assert!(parse(&"!".repeat(500)).is_err());
        assert!(parse(&format!("{}a", "a || ".repeat(5000))).is_err());
    }

    #[test]
    fn without_only_loosens() {
        let e = parse("record.a == auth.id && next.a == record.a || auth.role == 'owner'").unwrap();
        assert_eq!(e.without("next"), parse("record.a == auth.id && true || auth.role == 'owner'").unwrap());
        assert_eq!(parse("!(next.a == 1)").unwrap().without("next"), parse("!false").unwrap());
    }

    #[test]
    fn an_expression_written_out_reads_back_the_same() {
        for src in [
            "a == 1 || b == 2 && !c",
            "(a || b) && !(c == \"x\\\"y\")",
            "a - (b - c) > -2 * d",
            "auth.can(\"x:y\") && record.x in [1, 2, 3]",
        ] {
            let e = parse(src).unwrap();
            assert_eq!(parse(&e.to_string()).unwrap(), e, "{e}");
        }
    }
}
