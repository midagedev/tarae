//! JSON as the protocol uses it: a value, a parser and a writer of one line.
//!
//! Objects are kept and written in the order of their keys. Integers from `i64::MIN` to `u64::MAX` are exact;
//! other numbers are `f64`. The tests hold it against `serde_json`.

use std::fmt::{self, Write as _};
use std::io::{self, Write as _};
use std::ops::{Index, IndexMut};
use std::os::unix::net::UnixStream;

use tarae_vt::lists::Grow;
use tarae_vt::table::Table;

/// How deep arrays and objects may nest. The parser recurses, and a request is any program's to write.
const MAX_DEPTH: usize = 127;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Number {
    Unsigned(u64),
    /// Below zero.
    Negative(i64),
    /// Always finite.
    Float(f64),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Value {
    #[default]
    Null,
    Bool(bool),
    Number(Number),
    String(String),
    Array(Vec<Value>),
    Object(Table<String, Value>),
}

/// `json!({"key": value, …})` is an object, `json!(value)` a value: of anything [`Value`] is `From`.
macro_rules! json {
    ({ $($key:literal : $value:expr),* $(,)? }) => {
        $crate::json::Value::object([$(($key, $crate::json::Value::from($value))),*])
    };
    ($value:expr) => {
        $crate::json::Value::from($value)
    };
}
pub(crate) use json;

static NULL: Value = Value::Null;

impl Value {
    pub fn object<const N: usize>(entries: [(&str, Value); N]) -> Value {
        let mut object = Table::new();
        for (key, value) in entries {
            object.insert(key.to_owned(), value);
        }
        Value::Object(object)
    }

    /// Entry `key` of an object. `None` when there is none, or this is no object.
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Object(object) => object.get(key),
            _ => None,
        }
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        match self {
            Value::Object(object) => object.get_mut(key),
            _ => None,
        }
    }

    /// The value, leaving `Null` behind.
    pub fn take(&mut self) -> Value {
        std::mem::take(self)
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(text) => Some(text),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Value::Number(Number::Unsigned(value)) => Some(*value),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&Vec<Value>> {
        match self {
            Value::Array(items) => Some(items),
            _ => None,
        }
    }
}

/// `Null` for an entry there is not.
impl Index<&str> for Value {
    type Output = Value;

    fn index(&self, key: &str) -> &Value {
        self.get(key).unwrap_or(&NULL)
    }
}

/// Makes the entry if there is none, and an object of `Null`. Panics on any other value.
impl IndexMut<&str> for Value {
    fn index_mut(&mut self, key: &str) -> &mut Value {
        if self.is_null() {
            *self = Value::Object(Table::new());
        }
        match self {
            Value::Object(object) => object.of(key.to_owned()),
            _ => panic!("no object to put {key:?} in"),
        }
    }
}

impl From<&Value> for Value {
    fn from(value: &Value) -> Value {
        value.clone()
    }
}

impl From<bool> for Value {
    fn from(value: bool) -> Value {
        Value::Bool(value)
    }
}

impl From<u64> for Value {
    fn from(value: u64) -> Value {
        Value::Number(Number::Unsigned(value))
    }
}

impl From<usize> for Value {
    fn from(value: usize) -> Value {
        Value::from(value as u64)
    }
}

impl From<u32> for Value {
    fn from(value: u32) -> Value {
        Value::from(u64::from(value))
    }
}

impl From<u16> for Value {
    fn from(value: u16) -> Value {
        Value::from(u64::from(value))
    }
}

impl From<u8> for Value {
    fn from(value: u8) -> Value {
        Value::from(u64::from(value))
    }
}

impl From<i64> for Value {
    fn from(value: i64) -> Value {
        Value::Number(match u64::try_from(value) {
            Ok(value) => Number::Unsigned(value),
            Err(_) => Number::Negative(value),
        })
    }
}

impl From<i32> for Value {
    fn from(value: i32) -> Value {
        Value::from(i64::from(value))
    }
}

/// `Null` for what JSON has no number for.
impl From<f64> for Value {
    fn from(value: f64) -> Value {
        if value.is_finite() {
            Value::Number(Number::Float(value))
        } else {
            Value::Null
        }
    }
}

impl From<&str> for Value {
    fn from(value: &str) -> Value {
        Value::String(value.to_owned())
    }
}

impl From<String> for Value {
    fn from(value: String) -> Value {
        Value::String(value)
    }
}

impl From<&String> for Value {
    fn from(value: &String) -> Value {
        Value::String(value.clone())
    }
}

impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(value: Option<T>) -> Value {
        match value {
            Some(value) => value.into(),
            None => Value::Null,
        }
    }
}

impl<T: Into<Value>> From<Vec<T>> for Value {
    fn from(items: Vec<T>) -> Value {
        Value::Array(items.into_iter().map(Into::into).collect())
    }
}

impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Number::Unsigned(value) => write!(f, "{value}"),
            Number::Negative(value) => write!(f, "{value}"),
            Number::Float(value) => write_float(f, *value),
        }
    }
}

/// The fewest digits that read back as `value`, always with a point or an exponent.
fn write_float(f: &mut fmt::Formatter<'_>, value: f64) -> fmt::Result {
    let size = value.abs();
    if size == 0.0 || (1e-5..1e16).contains(&size) {
        // Never an exponent, and no point for a whole number.
        let point = if value.fract() == 0.0 { ".0" } else { "" };
        return write!(f, "{value}{point}");
    }
    let text = format!("{value:e}");
    match text.split_once('e') {
        Some((digits, exponent)) if !exponent.starts_with('-') => write!(f, "{digits}e+{exponent}"),
        _ => f.write_str(&text),
    }
}

/// What stands for each control character in a string that has no letter of its own, six bytes for each.
const CONTROLS: &str = concat!(
    "\\u0000\\u0001\\u0002\\u0003\\u0004\\u0005\\u0006\\u0007",
    "\\u0008\\u0009\\u000a\\u000b\\u000c\\u000d\\u000e\\u000f",
    "\\u0010\\u0011\\u0012\\u0013\\u0014\\u0015\\u0016\\u0017",
    "\\u0018\\u0019\\u001a\\u001b\\u001c\\u001d\\u001e\\u001f",
);

/// The same for U+0080 to U+009F, which JSON allows as they are: some terminals take them for the start of a sequence.
const HIGH_CONTROLS: &str = concat!(
    "\\u0080\\u0081\\u0082\\u0083\\u0084\\u0085\\u0086\\u0087",
    "\\u0088\\u0089\\u008a\\u008b\\u008c\\u008d\\u008e\\u008f",
    "\\u0090\\u0091\\u0092\\u0093\\u0094\\u0095\\u0096\\u0097",
    "\\u0098\\u0099\\u009a\\u009b\\u009c\\u009d\\u009e\\u009f",
);

/// Without any control character.
fn write_string(f: &mut fmt::Formatter<'_>, text: &str) -> fmt::Result {
    f.write_str("\"")?;
    // Where what is not written yet starts.
    let mut from = 0;
    for (at, &byte) in text.as_bytes().iter().enumerate() {
        // Most of what is written, in one step.
        if byte > b'\\' && byte != 0x7f && byte != 0xc2 {
            continue;
        }
        let escape = match byte {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            0x08 => "\\b",
            0x0c => "\\f",
            b'\n' => "\\n",
            b'\r' => "\\r",
            b'\t' => "\\t",
            0x00..=0x1f => {
                let start = usize::from(byte) * 6;
                &CONTROLS[start..start + 6]
            }
            0x7f => "\\u007f",
            // With what follows it, U+0080 to U+00BF.
            0xc2 => match text.as_bytes().get(at + 1) {
                Some(&next @ 0x80..=0x9f) => {
                    let start = usize::from(next - 0x80) * 6;
                    &HIGH_CONTROLS[start..start + 6]
                }
                _ => continue,
            },
            _ => continue,
        };
        f.write_str(&text[from..at])?;
        f.write_str(escape)?;
        from = if byte == 0xc2 { at + 2 } else { at + 1 };
    }
    f.write_str(&text[from..])?;
    f.write_str("\"")
}

/// On one line, without spaces.
impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Null => f.write_str("null"),
            Value::Bool(value) => write!(f, "{value}"),
            Value::Number(number) => write!(f, "{number}"),
            Value::String(text) => write_string(f, text),
            Value::Array(items) => {
                f.write_char('[')?;
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        f.write_char(',')?;
                    }
                    write!(f, "{item}")?;
                }
                f.write_char(']')
            }
            Value::Object(object) => {
                f.write_char('{')?;
                for (index, (key, value)) in object.iter().enumerate() {
                    if index > 0 {
                        f.write_char(',')?;
                    }
                    write_string(f, key)?;
                    write!(f, ":{value}")?;
                }
                f.write_char('}')
            }
        }
    }
}

/// Sends `value` as one line, in one piece: a socket has no buffer that would gather the parts.
pub fn write_line(out: &mut UnixStream, value: &Value) -> io::Result<()> {
    out.write_all(format!("{value}\n").as_bytes())
}

/// The one value `text` holds, or what is wrong with it.
pub fn parse(text: &str) -> Result<Value, String> {
    let mut parser = Parser { text, at: 0 };
    let value = parser.value(0).and_then(|value| {
        parser.space();
        if parser.at == text.len() {
            Ok(value)
        } else {
            Err("more after the value")
        }
    });
    value.map_err(|what| format!("JSON: {what} at byte {}", parser.at))
}

struct Parser<'a> {
    text: &'a str,
    at: usize,
}

type Parsed<T> = Result<T, &'static str>;

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    /// Steps over `byte` if it comes next.
    fn eat(&mut self, byte: u8) -> bool {
        let next = self.peek() == Some(byte);
        self.at += usize::from(next);
        next
    }

    fn space(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.peek() {
            self.at += 1;
        }
    }

    fn word(&mut self, word: &str, value: Value) -> Parsed<Value> {
        if self.text.as_bytes()[self.at..].starts_with(word.as_bytes()) {
            self.at += word.len();
            Ok(value)
        } else {
            Err("no value")
        }
    }

    /// A value inside of `depth` arrays and objects.
    fn value(&mut self, depth: usize) -> Parsed<Value> {
        self.space();
        match self.peek() {
            Some(b'n') => self.word("null", Value::Null),
            Some(b't') => self.word("true", Value::Bool(true)),
            Some(b'f') => self.word("false", Value::Bool(false)),
            Some(b'"') => Ok(Value::String(self.string()?)),
            Some(b'-' | b'0'..=b'9') => Ok(Value::Number(self.number()?)),
            Some(b'[' | b'{') if depth == MAX_DEPTH => Err("nested too deep"),
            Some(b'[') => self.array(depth + 1),
            Some(b'{') => self.object(depth + 1),
            _ => Err("no value"),
        }
    }

    fn array(&mut self, depth: usize) -> Parsed<Value> {
        self.at += 1;
        let mut items = Vec::new();
        self.space();
        if self.eat(b']') {
            return Ok(Value::Array(items));
        }
        loop {
            items.put(self.value(depth)?);
            self.space();
            if self.eat(b']') {
                return Ok(Value::Array(items));
            }
            if !self.eat(b',') {
                return Err("no comma or end of the array");
            }
        }
    }

    /// Of entries with the same key the last one counts.
    fn object(&mut self, depth: usize) -> Parsed<Value> {
        self.at += 1;
        let mut object = Table::new();
        self.space();
        if self.eat(b'}') {
            return Ok(Value::Object(object));
        }
        loop {
            self.space();
            if self.peek() != Some(b'"') {
                return Err("no key");
            }
            let key = self.string()?;
            self.space();
            if !self.eat(b':') {
                return Err("no colon");
            }
            let value = self.value(depth)?;
            object.insert(key, value);
            self.space();
            if self.eat(b'}') {
                return Ok(Value::Object(object));
            }
            if !self.eat(b',') {
                return Err("no comma or end of the object");
            }
        }
    }

    fn digits(&mut self) -> Parsed<()> {
        let from = self.at;
        while let Some(b'0'..=b'9') = self.peek() {
            self.at += 1;
        }
        if self.at == from {
            return Err("no digit");
        }
        Ok(())
    }

    fn whole(&mut self) -> Parsed<()> {
        if !self.eat(b'0') {
            return self.digits();
        }
        if let Some(b'0'..=b'9') = self.peek() {
            return Err("a number that starts with 0");
        }
        Ok(())
    }

    fn fraction(&mut self) -> Parsed<()> {
        if self.eat(b'.') {
            self.digits()
        } else {
            Ok(())
        }
    }

    fn exponent(&mut self) -> Parsed<()> {
        if !self.eat(b'e') && !self.eat(b'E') {
            return Ok(());
        }
        if !self.eat(b'+') {
            self.eat(b'-');
        }
        self.digits()
    }

    fn number(&mut self) -> Parsed<Number> {
        let from = self.at;
        let negative = self.eat(b'-');
        self.whole()?;
        let whole = self.at;
        self.fraction()?;
        self.exponent()?;
        let text = &self.text[from..self.at];
        if self.at == whole {
            if negative {
                // There is no integer -0.
                match text.parse::<i64>() {
                    Ok(value) if value != 0 => return Ok(Number::Negative(value)),
                    _ => {}
                }
            } else if let Ok(value) = text.parse::<u64>() {
                return Ok(Number::Unsigned(value));
            }
        }
        match text.parse::<f64>() {
            Ok(value) if value.is_finite() => Ok(Number::Float(value)),
            _ => Err("a number out of range"),
        }
    }

    fn string(&mut self) -> Parsed<String> {
        self.at += 1;
        let mut out = String::new();
        loop {
            let from = self.at;
            while self
                .peek()
                .is_some_and(|byte| byte >= 0x20 && byte != b'"' && byte != b'\\')
            {
                self.at += 1;
            }
            out.push_str(&self.text[from..self.at]);
            if self.eat(b'"') {
                return Ok(out);
            }
            if !self.eat(b'\\') {
                return Err(match self.peek() {
                    Some(_) => "a control character in a string",
                    None => "no end of the string",
                });
            }
            out.put(self.escape()?);
        }
    }

    /// What comes after a backslash.
    fn escape(&mut self) -> Parsed<char> {
        let Some(byte) = self.peek() else {
            return Err("no end of the string");
        };
        let ch = match byte {
            b'"' | b'\\' | b'/' => char::from(byte),
            b'b' => '\u{8}',
            b'f' => '\u{c}',
            b'n' => '\n',
            b'r' => '\r',
            b't' => '\t',
            b'u' => {
                self.at += 1;
                return self.unicode();
            }
            _ => return Err("no such escape"),
        };
        self.at += 1;
        Ok(ch)
    }

    fn unicode(&mut self) -> Parsed<char> {
        let mut code = self.hex4()?;
        if let 0xd800..=0xdbff = code {
            // The first half of a character beyond U+FFFF.
            if !(self.eat(b'\\') && self.eat(b'u')) {
                return Err("half a surrogate pair");
            }
            let second = self.hex4()?;
            let 0xdc00..=0xdfff = second else {
                return Err("half a surrogate pair");
            };
            code = 0x10000 + ((code - 0xd800) << 10) + (second - 0xdc00);
        }
        char::from_u32(code).ok_or("half a surrogate pair")
    }

    fn hex4(&mut self) -> Parsed<u32> {
        let mut code = 0;
        for _ in 0..4u32 {
            let digit = self.peek().and_then(|byte| char::from(byte).to_digit(16));
            let Some(digit) = digit else {
                return Err("no hexadecimal digit");
            };
            code = code * 16 + digit;
            self.at += 1;
        }
        Ok(code)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    /// The same value for the other implementation.
    fn theirs(value: &Value) -> serde_json::Value {
        match value {
            Value::Null => serde_json::Value::Null,
            Value::Bool(value) => (*value).into(),
            Value::Number(Number::Unsigned(value)) => (*value).into(),
            Value::Number(Number::Negative(value)) => (*value).into(),
            Value::Number(Number::Float(value)) => (*value).into(),
            Value::String(text) => text.as_str().into(),
            Value::Array(items) => items.iter().map(theirs).collect::<Vec<_>>().into(),
            Value::Object(object) => serde_json::Value::Object(
                object
                    .iter()
                    .map(|(key, value)| (key.clone(), theirs(value)))
                    .collect(),
            ),
        }
    }

    fn has_float(value: &Value) -> bool {
        match value {
            Value::Number(Number::Float(_)) => true,
            Value::Array(items) => items.iter().any(has_float),
            Value::Object(object) => object.values().any(has_float),
            _ => false,
        }
    }

    /// Equal to the last bit of a float.
    fn agree(ours: &Value, other: &serde_json::Value) -> bool {
        match (ours, other) {
            (Value::Number(Number::Float(a)), serde_json::Value::Number(b)) => {
                other.is_f64() && b.as_f64().map(f64::to_bits) == Some(a.to_bits())
            }
            (Value::Array(a), serde_json::Value::Array(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| agree(a, b))
            }
            (Value::Object(a), serde_json::Value::Object(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .zip(b)
                        .all(|((ka, a), (kb, b))| ka == kb && agree(a, b))
            }
            _ => theirs(ours) == *other,
        }
    }

    /// Both take `text` for the same value, or neither takes it.
    fn check(text: &str) -> Result<(), TestCaseError> {
        match (parse(text), serde_json::from_str::<serde_json::Value>(text)) {
            (Ok(ours), Ok(other)) => {
                prop_assert!(agree(&ours, &other), "{text:?}: {ours} and {other}");
            }
            (Err(_), Err(_)) => {}
            (ours, other) => prop_assert!(false, "{text:?}: {ours:?} and {other:?}"),
        }
        Ok(())
    }

    /// serde_json leaves DEL and U+0080 to U+009F as they are.
    fn controls_escaped(text: &str) -> String {
        text.chars()
            .map(|ch| match ch {
                '\u{7f}'..='\u{9f}' => format!("\\u{:04x}", u32::from(ch)),
                _ => ch.to_string(),
            })
            .collect()
    }

    fn string() -> impl Strategy<Value = String> {
        prop_oneof![
            any::<String>(),
            "[\\x00-\\x7f]{0,12}",
            // Two bytes each, and those around them that need no escape.
            "[\u{7e}-\u{c1}\u{7ff}\u{800}a\"\n]{0,8}",
            "[a-z\"\\\\/\u{2028}한😀]{0,8}",
        ]
    }

    fn value() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::from),
            any::<u64>().prop_map(Value::from),
            any::<i64>().prop_map(Value::from),
            (-100i64..100).prop_map(Value::from),
            // Every bit pattern, sizes near where the notation changes, and times in milliseconds.
            any::<u64>().prop_map(|bits| Value::from(f64::from_bits(bits))),
            (1u32..100_000, -25i32..25)
                .prop_map(|(digits, by)| Value::from(f64::from(digits) * 10f64.powi(by))),
            (0f64..1e6).prop_map(Value::from),
            string().prop_map(Value::from),
        ];
        leaf.prop_recursive(5, 40, 6, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..6).prop_map(Value::Array),
                prop::collection::btree_map(string(), inner, 0..6)
                    .prop_map(|it| Value::Object(it.into_iter().collect())),
            ]
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::with_cases(4000) })]

        #[test]
        fn written_like_serde_json_and_read_back(value in value()) {
            let text = value.to_string();
            let other = controls_escaped(&theirs(&value).to_string());
            if has_float(&value) {
                // Halfway between two shortest forms (`….25` as `….2` or `….3`) each side has its own choice.
                prop_assert_eq!(text.len(), other.len(), "{} and {}", text, other);
                prop_assert_eq!(parse(&other), Ok(value.clone()));
                check(&text)?;
            } else {
                prop_assert_eq!(&text, &other);
            }
            prop_assert_eq!(parse(&text), Ok(value.clone()));
            let pretty = serde_json::to_string_pretty(&theirs(&value)).unwrap();
            prop_assert_eq!(parse(&pretty), Ok(value));
        }

        /// Text one edit away from JSON.
        #[test]
        fn broken_text_is_judged_alike(
            value in value(),
            at in any::<prop::sample::Index>(),
            cut in 0usize..3,
            put in "[\\[\\]{}:,\"\\\\/ \t\n\x01a-funtrl0-9.eE+-]{0,3}",
        ) {
            let mut text: Vec<char> = value.to_string().chars().collect();
            let from = at.index(text.len() + 1);
            text.splice(from..text.len().min(from + cut), put.chars());
            check(&text.into_iter().collect::<String>())?;
        }

        #[test]
        fn strings_with_escapes(parts in prop::collection::vec(prop_oneof![
            any::<u16>().prop_map(|code| format!("\\u{code:04x}")),
            (0xd800u16..0xe000).prop_map(|code| format!("\\u{code:04X}")),
            prop::char::range('\u{10000}', '\u{10ffff}').prop_map(|ch| {
                let mut units = [0; 2];
                ch.encode_utf16(&mut units);
                format!("\\u{:04x}\\u{:04x}", units[0], units[1])
            }),
            "\\\\[\"\\\\/bfnrtux0]",
            "[a-z한 ]{1,3}",
        ], 0..6)) {
            check(&format!("\"{}\"", parts.concat()))?;
        }

        #[test]
        fn numbers(text in "-?[0-9]{0,22}(\\.[0-9]{0,20})?([eE][+-]?[0-9]{0,3})?") {
            check(&text)?;
        }
    }

    #[test]
    fn no_control_character_is_written() {
        for ch in (0..0xa0)
            .filter_map(char::from_u32)
            .filter(|ch| ch.is_control())
        {
            for text in [
                format!("{ch}"),
                format!("a{ch}{ch}é{ch}"),
                format!("\u{a0}{ch}한"),
            ] {
                let written = Value::from(text.clone()).to_string();
                assert!(!written.contains(char::is_control), "{written:?}");
                assert_eq!(parse(&written), Ok(Value::from(text)));
            }
        }
        // Their second bytes are those of controls.
        assert_eq!(Value::from("\u{a0}ß한😀").to_string(), "\"\u{a0}ß한😀\"");
        assert_eq!(
            Value::from("\u{9b}31m\u{7f}").to_string(),
            r#""\u009b31m\u007f""#
        );
    }

    #[test]
    fn hand_picked() {
        for text in [
            "",
            " ",
            "null",
            " \t\r\n1 ",
            "\u{a0}1",
            "\u{feff}1",
            "nul",
            "nulls",
            "True",
            "[1,]",
            "[,1]",
            "[1 2]",
            "{\"a\":1,}",
            "{\"a\" 1}",
            "{a:1}",
            "{\"a\":1,\"a\":2}",
            "{\"b\":1,\"a\":{}}",
            "{}{}",
            "-",
            "-0",
            "-0.0",
            "0",
            "00",
            "01",
            "1.",
            ".5",
            "1e5",
            "1e",
            "1e400",
            "-1e400",
            "1e-400",
            "18446744073709551615",
            "18446744073709551616",
            "-9223372036854775808",
            "-9223372036854775809",
            "\"a",
            "\"\\",
            "\"\\u12",
            "\"\\u+123\"",
            "\"\\ud83d\\ude00\"",
            "\"\\ud83d\"",
            "\"\\ud83d\\n\"",
            "\"\\ud83d\\ud83d\"",
            "\"\\ude00\"",
            "\"\u{7f}\"",
            "\"\n\"",
        ] {
            check(text).unwrap();
        }
    }

    #[test]
    fn nesting_is_limited_where_serde_json_limits_it() {
        for (open, close) in [("[", "]"), ("{\"a\":", "}")] {
            for depth in 125..131 {
                let text = format!("{}1{}", open.repeat(depth), close.repeat(depth));
                check(&text).unwrap();
                assert_eq!(parse(&text).is_ok(), depth <= MAX_DEPTH, "{depth}");
            }
        }
        assert!(parse(&"[".repeat(1 << 20)).is_err());
    }

    #[test]
    fn access() {
        let mut value = json!({"a": 1, "b": "x", "c": Value::Null, "d": json!({"e": true})});
        assert_eq!(value["a"].as_u64(), Some(1));
        assert_eq!(value["d"]["e"].as_bool(), Some(true));
        assert!(value["b"].as_str() == Some("x") && value["c"].is_null());
        assert!(value["none"]["deeper"].is_null() && value.get("none").is_none());
        value["f"] = json!(1.5);
        value["d"]["e"] = json!(vec!["y"]);
        assert_eq!(value["d"].take().to_string(), r#"{"e":["y"]}"#);
        assert_eq!(
            value.to_string(),
            r#"{"a":1,"b":"x","c":null,"d":null,"f":1.5}"#
        );
        assert_eq!(json!(-5), parse("-5").unwrap());
        assert_eq!(json!(f64::NAN), Value::Null);
    }
}
