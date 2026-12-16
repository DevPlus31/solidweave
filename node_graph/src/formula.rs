//! Formulas on number inputs: `x=n0.N / 2 - 5`, or a plain `x=90`.
//!
//! Sliders hold the numbers a user should adjust. The rest of a part's
//! numbers either follow from those or never change, and a formula says which:
//! `+ - * /`, brackets, outputs of other nodes (`n0.N`), `pi`, and the
//! functions in `FUNCTIONS` (angles in degrees, as in the nodes).
//!
//! `Display` writes a formula in one standard way, which parses back to the
//! same formula, so saved files, undo and revisions can compare text.

use crate::graph::NodeId;
use crate::path::Path;
use crate::pick::{Picks, Route};
use crate::value::Value;
use std::fmt;
use std::sync::Arc;

/// Longest formula accepted. It also bounds how deeply one can nest, and so
/// the recursion below.
const MAX_CHARS: usize = 500;

/// (name, number of arguments, what it computes)
type Function = (&'static str, usize, fn(&[f64]) -> f64);
const FUNCTIONS: [Function; 13] = [
    ("sqrt", 1, |a| a[0].sqrt()),
    ("abs", 1, |a| a[0].abs()),
    ("round", 1, |a| a[0].round()),
    ("floor", 1, |a| a[0].floor()),
    ("ceil", 1, |a| a[0].ceil()),
    ("min", 2, |a| a[0].min(a[1])),
    ("max", 2, |a| a[0].max(a[1])),
    ("sin", 1, |a| a[0].to_radians().sin()),
    ("cos", 1, |a| a[0].to_radians().cos()),
    ("tan", 1, |a| a[0].to_radians().tan()),
    ("asin", 1, |a| a[0].asin().to_degrees()),
    ("acos", 1, |a| a[0].acos().to_degrees()),
    ("atan", 1, |a| a[0].atan().to_degrees()),
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Op {
    Add,
    Sub,
    Mul,
    Div,
}

impl Op {
    fn symbol(self) -> char {
        match self {
            Op::Add => '+',
            Op::Sub => '-',
            Op::Mul => '*',
            Op::Div => '/',
        }
    }
    fn precedence(self) -> u8 {
        match self {
            Op::Add | Op::Sub => 1,
            Op::Mul | Op::Div => 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Formula {
    Number(f64),
    /// An output of another node, by the port's name.
    Pin(NodeId, String),
    Negate(Box<Formula>),
    Binary(Op, Box<Formula>, Box<Formula>),
    /// An index into `FUNCTIONS`, and its arguments.
    Call(usize, Vec<Formula>),
}

impl Formula {
    pub fn parse(text: &str) -> Result<Formula, String> {
        if text.chars().count() > MAX_CHARS {
            return Err(format!("a formula can have at most {MAX_CHARS} characters"));
        }
        let mut p = Parser { tokens: tokens(text)?, at: 0 };
        let f = p.sum()?;
        match p.next() {
            None => Ok(f),
            Some(t) => Err(format!("did not expect {t} in '{text}'")),
        }
    }

    /// The outputs it reads, each once.
    pub fn pins(&self) -> Vec<(NodeId, &str)> {
        pins_of(std::iter::once(self))
    }

    fn collect_pins<'a>(&'a self, out: &mut Vec<(NodeId, &'a str)>) {
        match self {
            Formula::Number(_) => {}
            Formula::Pin(node, output) => {
                if !out.contains(&(*node, output)) {
                    out.push((*node, output));
                }
            }
            Formula::Negate(f) => f.collect_pins(out),
            Formula::Binary(_, a, b) => {
                a.collect_pins(out);
                b.collect_pins(out);
            }
            Formula::Call(_, args) => args.iter().for_each(|a| a.collect_pins(out)),
        }
    }

    /// Its value, `pin` giving the value of each output it reads.
    pub fn value(&self, pin: &dyn Fn(NodeId, &str) -> f64) -> f64 {
        match self {
            Formula::Number(n) => *n,
            Formula::Pin(node, output) => pin(*node, output),
            Formula::Negate(f) => -f.value(pin),
            Formula::Binary(op, a, b) => {
                let (a, b) = (a.value(pin), b.value(pin));
                match op {
                    Op::Add => a + b,
                    Op::Sub => a - b,
                    Op::Mul => a * b,
                    Op::Div => a / b,
                }
            }
            Formula::Call(f, args) => {
                let args: Vec<f64> = args.iter().map(|a| a.value(pin)).collect();
                FUNCTIONS[*f].2(&args)
            }
        }
    }

    /// Writes it, in brackets if it binds less tightly than `least`.
    fn write(&self, f: &mut fmt::Formatter, least: u8) -> fmt::Result {
        let own = match self {
            Formula::Binary(op, ..) => op.precedence(),
            _ => 3,
        };
        if own < least {
            write!(f, "(")?;
        }
        match self {
            Formula::Number(n) => write!(f, "{n}")?,
            Formula::Pin(node, output) => write!(f, "n{}.{output}", node.0)?,
            Formula::Negate(x) => {
                write!(f, "-")?;
                x.write(f, 3)?;
            }
            Formula::Binary(op, a, b) => {
                a.write(f, own)?;
                write!(f, " {} ", op.symbol())?;
                // Brackets even for a + (b + c): rounding can differ.
                b.write(f, own + 1)?;
            }
            Formula::Call(i, args) => {
                write!(f, "{}(", FUNCTIONS[*i].0)?;
                for (k, a) in args.iter().enumerate() {
                    if k > 0 {
                        write!(f, ", ")?;
                    }
                    a.write(f, 0)?;
                }
                write!(f, ")")?;
            }
        }
        if own < least {
            write!(f, ")")?;
        }
        Ok(())
    }
}

fn pins_of<'a>(formulas: impl Iterator<Item = &'a Formula>) -> Vec<(NodeId, &'a str)> {
    let mut out = Vec::new();
    formulas.for_each(|f| f.collect_pins(&mut out));
    out
}

/// What an input is set to when it is not simply wired.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Setting {
    Number(Formula),
    /// An outline's points, each number a formula.
    Path(Path<Formula>),
    Pick(Picks<Formula>),
    Route(Route<Formula>),
    /// A text in double quotes.
    Text(String),
}

impl Setting {
    /// The outputs it reads, each once.
    pub fn pins(&self) -> Vec<(NodeId, &str)> {
        match self {
            Setting::Number(f) => f.pins(),
            Setting::Path(p) => pins_of(p.numbers()),
            Setting::Pick(p) => pins_of(p.numbers()),
            Setting::Route(r) => pins_of(r.numbers()),
            Setting::Text(_) => Vec::new(),
        }
    }

    /// Its value, or what is wrong with it: "comes out as inf, …".
    pub fn value(&self, pin: &dyn Fn(NodeId, &str) -> f64) -> Result<Value, String> {
        let unusable = |v: f64| format!("comes out as {v}, not a usable number");
        fn usable<'a>(written: impl Iterator<Item = &'a Formula>, values: impl Iterator<Item = &'a f64>) -> Result<(), String> {
            match written.zip(values).find(|(_, v)| !v.is_finite()) {
                Some((f, v)) => Err(format!("cannot be drawn: {f} comes out as {v}, not a usable number")),
                None => Ok(()),
            }
        }
        match self {
            Setting::Number(f) => {
                let v = f.value(pin);
                if v.is_finite() { Ok(Value::Number(v)) } else { Err(unusable(v)) }
            }
            Setting::Path(p) => {
                let path = p.map(|f| f.value(pin));
                usable(p.numbers(), path.numbers())?;
                Ok(Value::Path(Arc::new(path)))
            }
            Setting::Pick(p) => {
                let picks = p.map(|f| f.value(pin));
                usable(p.numbers(), picks.numbers())?;
                Ok(Value::Pick(Arc::new(picks)))
            }
            Setting::Route(r) => {
                let route = r.map(|f| f.value(pin));
                usable(r.numbers(), route.numbers())?;
                Ok(Value::Route(Arc::new(route)))
            }
            Setting::Text(t) => Ok(Value::Text(Arc::new(t.clone()))),
        }
    }
}

impl fmt::Display for Setting {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Setting::Number(n) => n.fmt(f),
            Setting::Path(p) => p.fmt(f),
            Setting::Pick(p) => p.fmt(f),
            Setting::Route(r) => r.fmt(f),
            Setting::Text(t) => write!(f, "\"{t}\""),
        }
    }
}

impl fmt::Display for Formula {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.write(f, 0)
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Number(f64),
    Word(String),
    Pin(NodeId, String),
    /// An operator, a bracket or a comma.
    Sign(char),
}

impl fmt::Display for Token {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Token::Number(n) => write!(f, "{n}"),
            Token::Word(w) => write!(f, "'{w}'"),
            Token::Pin(n, o) => write!(f, "n{}.{o}", n.0),
            Token::Sign(c) => write!(f, "'{c}'"),
        }
    }
}

fn tokens(text: &str) -> Result<Vec<Token>, String> {
    let mut out = Vec::new();
    let mut rest = text.trim_start();
    while let Some(c) = rest.chars().next() {
        let length = if c.is_ascii_digit() || c == '.' {
            // Digits, a point, and an exponent such as 1e-3.
            let mut before = ' ';
            rest.find(|c: char| {
                let part = c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E') || (matches!(c, '+' | '-') && matches!(before, 'e' | 'E'));
                before = c;
                !part
            })
            .unwrap_or(rest.len())
        } else if c.is_ascii_alphabetic() {
            rest.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.'))).unwrap_or(rest.len())
        } else {
            c.len_utf8()
        };
        let (word, after) = rest.split_at(length);
        out.push(match c {
            '0'..='9' | '.' => {
                let number = word.parse().ok().filter(|n: &f64| n.is_finite());
                Token::Number(number.ok_or_else(|| format!("'{word}' is not a number"))?)
            }
            '+' | '-' | '*' | '/' | '(' | ')' | ',' => Token::Sign(c),
            _ if c.is_ascii_alphabetic() => match word.split_once('.') {
                Some((node, output)) => {
                    let id = node.strip_prefix('n').and_then(|n| n.parse().ok()).map(NodeId);
                    Token::Pin(id.ok_or_else(|| format!("'{word}' should be a node's output, such as n3.N"))?, output.to_string())
                }
                None => Token::Word(word.to_string()),
            },
            _ => return Err(format!("did not expect '{c}' in '{text}'")),
        });
        rest = after.trim_start();
    }
    Ok(out)
}

/// Recursive descent: a sum of products of signed values.
struct Parser {
    tokens: Vec<Token>,
    at: usize,
}

impl Parser {
    fn next(&mut self) -> Option<Token> {
        let t = self.tokens.get(self.at).cloned();
        self.at += 1;
        t
    }

    fn take(&mut self, sign: char) -> bool {
        let found = self.tokens.get(self.at) == Some(&Token::Sign(sign));
        self.at += usize::from(found);
        found
    }

    fn expect(&mut self, sign: char) -> Result<(), String> {
        if self.take(sign) { Ok(()) } else { Err(format!("a '{sign}' is missing")) }
    }

    fn sum(&mut self) -> Result<Formula, String> {
        let mut f = self.product()?;
        loop {
            let op = if self.take('+') {
                Op::Add
            } else if self.take('-') {
                Op::Sub
            } else {
                return Ok(f);
            };
            f = Formula::Binary(op, Box::new(f), Box::new(self.product()?));
        }
    }

    fn product(&mut self) -> Result<Formula, String> {
        let mut f = self.signed()?;
        loop {
            let op = if self.take('*') {
                Op::Mul
            } else if self.take('/') {
                Op::Div
            } else {
                return Ok(f);
            };
            f = Formula::Binary(op, Box::new(f), Box::new(self.signed()?));
        }
    }

    fn signed(&mut self) -> Result<Formula, String> {
        if self.take('-') {
            return Ok(match self.signed()? {
                Formula::Number(n) => Formula::Number(-n),
                f => Formula::Negate(Box::new(f)),
            });
        }
        match self.next() {
            Some(Token::Number(n)) => Ok(Formula::Number(n)),
            Some(Token::Pin(node, output)) => Ok(Formula::Pin(node, output)),
            Some(Token::Sign('(')) => {
                let f = self.sum()?;
                self.expect(')')?;
                Ok(f)
            }
            Some(Token::Word(w)) if w == "pi" => Ok(Formula::Number(std::f64::consts::PI)),
            Some(Token::Word(w)) => {
                let Some(i) = FUNCTIONS.iter().position(|f| f.0 == w) else {
                    let names: Vec<&str> = FUNCTIONS.iter().map(|f| f.0).collect();
                    return Err(format!("'{w}' is not known; use outputs such as n3.N, numbers, pi, and {}", names.join(", ")));
                };
                self.expect('(')?;
                let mut args = vec![self.sum()?];
                while self.take(',') {
                    args.push(self.sum()?);
                }
                self.expect(')')?;
                let takes = FUNCTIONS[i].1;
                if args.len() != takes {
                    return Err(format!("{w} takes {takes} number{}, got {}", if takes == 1 { "" } else { "s" }, args.len()));
                }
                Ok(Formula::Call(i, args))
            }
            Some(t) => Err(format!("expected a number, not {t}")),
            None => Err("the formula stops where a number should come".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(text: &str) -> f64 {
        // n<k>.N is worth k.
        Formula::parse(text).unwrap_or_else(|e| panic!("{text}: {e}")).value(&|n, _| n.0 as f64)
    }

    #[test]
    fn arithmetic_follows_the_usual_order() {
        for (text, expected) in [
            ("90", 90.0),
            ("-2.5", -2.5),
            ("1e-3", 0.001),
            ("2E+2 - 1", 199.0),
            ("2 + 3 * 4", 14.0),
            ("(2 + 3) * 4", 20.0),
            ("10 - 4 - 3", 3.0),
            ("24 / 4 / 3", 2.0),
            ("2 - -3", 5.0),
            ("-n4.N * 2", -8.0),
            ("n60.N/2-5", 25.0),
            ("min(n3.N, n2.N + 4) + max(1, 2)", 5.0),
            ("sqrt(n9.N) + abs(-1)", 4.0),
            ("2 * pi", std::f64::consts::TAU),
        ] {
            assert_eq!(value(text), expected, "{text}");
        }
        // Angles are in degrees.
        assert!((value("sin(30)") - 0.5).abs() < 1e-12 && (value("atan(1)") - 45.0).abs() < 1e-12);
    }

    #[test]
    fn written_text_reads_back_as_the_same_formula() {
        for (text, standard) in [
            ("n1.N/2-5", "n1.N / 2 - 5"),
            ("((2))", "2"),
            ("(1+2)*3", "(1 + 2) * 3"),
            ("1+(2*3)", "1 + 2 * 3"),
            ("1-(2-3)", "1 - (2 - 3)"),
            ("8/(4/2)", "8 / (4 / 2)"),
            ("-(n1.N+1)", "-(n1.N + 1)"),
            ("- -n1.N", "--n1.N"),
            ("min( 1 ,n2.N )", "min(1, n2.N)"),
        ] {
            let f = Formula::parse(text).unwrap();
            assert_eq!(f.to_string(), standard);
            assert_eq!(Formula::parse(standard).unwrap(), f);
        }
    }

    #[test]
    fn mistakes_are_explained() {
        for (text, expected) in [
            ("", "stops where a number"),
            ("2 +", "stops where a number"),
            ("(1 + 2", "a ')' is missing"),
            ("1 2", "did not expect 2"),
            ("width / 2", "'width' is not known; use outputs such as n3.N"),
            ("width.N / 2", "should be a node's output"),
            ("min(1)", "min takes 2 numbers, got 1"),
            ("1.2.3", "'1.2.3' is not a number"),
            ("1e999", "is not a number"),
            ("2 % 3", "did not expect '%'"),
            ("2 × 3", "did not expect '×'"),
            (&"(".repeat(501), "at most 500"),
        ] {
            let e = Formula::parse(text).unwrap_err();
            assert!(e.contains(expected), "{text:?}: got {e:?}");
        }
        assert!(Formula::parse(&"(".repeat(500)).is_err());
    }

    #[test]
    fn each_output_is_listed_once() {
        let f = Formula::parse("n1.N + n2.S * n1.N").unwrap();
        assert_eq!(f.pins(), [(NodeId(1), "N"), (NodeId(2), "S")]);
    }
}
