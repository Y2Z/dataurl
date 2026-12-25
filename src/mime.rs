//! MIME type parsing and serialization, as defined by the WHATWG MIME Sniffing
//! Standard (<https://mimesniff.spec.whatwg.org/#parsing-a-mime-type>).
//!
//! This is the parser used for data URLs, but it works for any MIME type,
//! such as the value of a `Content-Type` header:
//!
//! ```
//! use dataurl::mime::MimeType;
//!
//! let mime_type: MimeType = "Text/HTML; charset=\"Shift_JIS\"; foo=bar".parse()?;
//! assert_eq!(mime_type.essence(), "text/html");
//! assert_eq!(mime_type.main_type(), "text");
//! assert_eq!(mime_type.subtype(), "html");
//! assert_eq!(mime_type.charset(), Some("Shift_JIS"));
//! assert_eq!(mime_type.to_string(), "text/html;charset=Shift_JIS;foo=bar");
//! # Ok::<(), dataurl::Error>(())
//! ```

use encoding_rs::Encoding;
use std::fmt;
use std::str::FromStr;

use crate::Error;

pub(crate) type Parameters = Vec<(String, String)>;

const TEXTUAL_MEDIA_TYPES: &[&str] = &[
    "application/dart",
    "application/ecmascript",
    "application/graphql",
    "application/javascript",
    "application/json",
    "application/jwt",
    "application/rtf",
    "application/sql",
    "application/toml",
    "application/x-javascript",
    "application/x-sh",
    "application/x-www-form-urlencoded",
    "application/x-yaml",
    "application/xml",
    "application/xml-dtd",
    "application/yaml",
];

/// Returns true if the media type isn't a textual one.
///
/// Matching is case-insensitive and ignores parameters. `text/*`, `*+xml`, `*+json`, `*+yaml`,
/// and common textual `application/*` types (such as JSON, JavaScript, XML, YAML, TOML, SQL,
/// GraphQL, and shell scripts) are considered textual.
///
/// ```
/// use dataurl::mime;
///
/// assert!(!mime::is_binary("text/html; charset=utf-8"));
/// assert!(!mime::is_binary("image/svg+xml"));
/// assert!(!mime::is_binary("application/json"));
/// assert!(mime::is_binary("image/png"));
/// ```
pub fn is_binary(media_type: &str) -> bool {
    let essence = media_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim_matches(is_http_whitespace)
        .to_ascii_lowercase();
    is_binary_essence(&essence)
}

pub(crate) fn is_binary_essence(essence: &str) -> bool {
    let is_textual = essence.starts_with("text/")
        || essence.ends_with("+xml")
        || essence.ends_with("+json")
        || essence.ends_with("+yaml")
        || TEXTUAL_MEDIA_TYPES.contains(&essence);

    !is_textual
}

/// A parsed MIME type: its essence (`type/subtype`, lowercase) and its parameters.
///
/// Parameter names are lowercase, and only the first occurrence of each is kept,
/// the way browsers do it. Parameters that aren't valid are dropped rather than
/// making the whole MIME type invalid.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MimeType {
    pub(crate) essence: String,
    pub(crate) parameters: Parameters,
}

impl MimeType {
    /// Creates a MIME type from its main type and subtype (e.g. `"text"` and `"html"`).
    ///
    /// ```
    /// use dataurl::MimeType;
    ///
    /// let mime = MimeType::new("Text", "HTML")?.with_parameter("charset", Some("UTF-8"))?;
    /// assert_eq!(mime.to_string(), "text/html;charset=UTF-8");
    /// # Ok::<(), dataurl::Error>(())
    /// ```
    pub fn new(main_type: &str, subtype: &str) -> Result<MimeType, Error> {
        if !is_valid_essence(main_type) || !is_valid_essence(subtype) {
            return Err(Error::InvalidMediaType);
        }
        Ok(MimeType {
            essence: format!(
                "{}/{}",
                main_type.to_ascii_lowercase(),
                subtype.to_ascii_lowercase()
            ),
            parameters: Vec::new(),
        })
    }

    /// Parses a MIME type, failing if its `type/subtype` part isn't valid.
    pub fn parse(input: &str) -> Result<MimeType, Error> {
        parse(input).ok_or(Error::InvalidMediaType)
    }

    /// The `type/subtype` part, lowercase (e.g. `"image/svg+xml"`).
    pub fn essence(&self) -> &str {
        &self.essence
    }

    /// The part before the slash (e.g. `"image"`).
    pub fn main_type(&self) -> &str {
        self.essence
            .split_once('/')
            .map_or("", |(main_type, _)| main_type)
    }

    /// The part after the slash (e.g. `"svg+xml"`).
    pub fn subtype(&self) -> &str {
        self.essence
            .split_once('/')
            .map_or("", |(_, subtype)| subtype)
    }

    /// Iterates over parameters as `(name, value)` pairs, in order.
    pub fn parameters(&self) -> impl Iterator<Item = (&str, &str)> {
        self.parameters
            .iter()
            .map(|(n, v)| (n.as_str(), v.as_str()))
    }

    /// Returns the value of a parameter (names are case-insensitive).
    pub fn parameter(&self, name: &str) -> Option<&str> {
        self.parameters
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The charset parameter, if present.
    pub fn charset(&self) -> Option<&str> {
        self.parameter("charset")
    }

    /// Returns true if this MIME type isn't a textual one (see [`is_binary`]).
    pub fn is_binary(&self) -> bool {
        is_binary_essence(&self.essence)
    }

    /// The character encoding declared by the `charset` parameter, if present and recognized.
    ///
    /// Uses WHATWG label matching without replacement encodings (matching browsers for
    /// `Content-Type` headers and `<meta>` elements). Returns `None` if `charset` is absent,
    /// empty, unknown, or a replacement encoding.
    pub fn encoding(&self) -> Option<&'static Encoding> {
        let charset = self.charset()?.trim();
        if charset.is_empty() {
            return None;
        }
        Encoding::for_label_no_replacement(charset.as_bytes())
    }

    /// Sets or replaces a parameter, or removes it with `None`.
    pub fn set_parameter(&mut self, name: &str, value: Option<&str>) -> Result<(), Error> {
        if !is_valid_essence(name) {
            return Err(Error::InvalidParameter);
        }
        let name = name.to_ascii_lowercase();

        match value {
            Some(value) => {
                if !value.chars().all(is_quoted_string_token_char) {
                    return Err(Error::InvalidParameter);
                }
                match self.parameters.iter_mut().find(|(n, _)| *n == name) {
                    Some((_, v)) => *v = value.to_string(),
                    None => self.parameters.push((name, value.to_string())),
                }
            }
            None => self.parameters.retain(|(n, _)| *n != name),
        }

        Ok(())
    }

    /// Builder-style version of [`set_parameter`](MimeType::set_parameter).
    pub fn with_parameter(mut self, name: &str, value: Option<&str>) -> Result<Self, Error> {
        self.set_parameter(name, value)?;
        Ok(self)
    }
}

impl fmt::Display for MimeType {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.essence)?;
        write_parameters(f, &self.parameters)
    }
}

impl FromStr for MimeType {
    type Err = Error;

    fn from_str(input: &str) -> Result<MimeType, Error> {
        MimeType::parse(input)
    }
}

impl TryFrom<&str> for MimeType {
    type Error = Error;

    fn try_from(input: &str) -> Result<MimeType, Error> {
        MimeType::parse(input)
    }
}

pub(crate) fn is_http_whitespace(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | ' ')
}

pub(crate) fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c)
}

fn is_quoted_string_token_char(c: char) -> bool {
    matches!(c, '\t' | ' '..='~' | '\u{80}'..='\u{ff}')
}

pub(crate) fn is_valid_essence(type_or_subtype: &str) -> bool {
    !type_or_subtype.is_empty() && type_or_subtype.chars().all(is_token_char)
}

/// Returns None if the input is not a valid MIME type.
pub(crate) fn parse(input: &str) -> Option<MimeType> {
    let s = input.trim_matches(is_http_whitespace);
    let b = s.as_bytes();

    let (top_level_type, rest) = s.split_once('/')?;
    if !is_valid_essence(top_level_type) {
        return None;
    }

    let subtype_end = rest.find(';').unwrap_or(rest.len());
    let subtype = rest[..subtype_end].trim_end_matches(is_http_whitespace);
    if !is_valid_essence(subtype) {
        return None;
    }

    let mut mime_type = MimeType {
        essence: format!(
            "{}/{}",
            top_level_type.to_ascii_lowercase(),
            subtype.to_ascii_lowercase()
        ),
        parameters: Vec::new(),
    };

    // All delimiters are ASCII, so byte offsets always land on char boundaries
    let mut pos = top_level_type.len() + 1 + subtype_end;
    while pos < b.len() {
        // Skip past the semicolon and any whitespace after it
        pos += 1;
        while pos < b.len() && is_http_whitespace(b[pos] as char) {
            pos += 1;
        }

        let name_start = pos;
        while pos < b.len() && b[pos] != b';' && b[pos] != b'=' {
            pos += 1;
        }
        let name = s[name_start..pos].to_ascii_lowercase();

        if pos < b.len() {
            if b[pos] == b';' {
                continue;
            }
            pos += 1; // Skip past "="
        }
        if pos >= b.len() {
            break;
        }

        let value: String = if b[pos] == b'"' {
            let (value, new_pos) = collect_http_quoted_string(s, pos);
            pos = new_pos;
            while pos < b.len() && b[pos] != b';' {
                pos += 1;
            }
            value
        } else {
            let value_start = pos;
            while pos < b.len() && b[pos] != b';' {
                pos += 1;
            }
            let value = s[value_start..pos].trim_end_matches(is_http_whitespace);
            if value.is_empty() {
                continue;
            }
            value.to_string()
        };

        if !name.is_empty()
            && name.chars().all(is_token_char)
            && value.chars().all(is_quoted_string_token_char)
            && !mime_type.parameters.iter().any(|(n, _)| *n == name)
        {
            mime_type.parameters.push((name, value));
        }
    }

    Some(mime_type)
}

// https://fetch.spec.whatwg.org/#collect-an-http-quoted-string (with extract-value set to true)
fn collect_http_quoted_string(s: &str, mut pos: usize) -> (String, usize) {
    let b = s.as_bytes();
    let mut value = String::new();

    pos += 1; // Skip past the opening quote
    loop {
        let start = pos;
        while pos < b.len() && b[pos] != b'"' && b[pos] != b'\\' {
            pos += 1;
        }
        value.push_str(&s[start..pos]);

        if pos >= b.len() {
            break;
        }

        let quote_or_backslash = b[pos];
        pos += 1;
        if quote_or_backslash == b'\\' {
            match s[pos..].chars().next() {
                Some(c) => {
                    value.push(c);
                    pos += c.len_utf8();
                }
                None => {
                    value.push('\\');
                    break;
                }
            }
        } else {
            break;
        }
    }

    (value, pos)
}

pub(crate) fn write_parameters<W: fmt::Write>(
    writer: &mut W,
    parameters: &[(String, String)],
) -> fmt::Result {
    for (name, value) in parameters {
        writer.write_char(';')?;
        writer.write_str(name)?;
        writer.write_char('=')?;
        if !value.is_empty() && value.chars().all(is_token_char) {
            writer.write_str(value)?;
        } else {
            writer.write_char('"')?;
            for c in value.chars() {
                if c == '"' || c == '\\' {
                    writer.write_char('\\')?;
                }
                writer.write_char(c)?;
            }
            writer.write_char('"')?;
        }
    }
    Ok(())
}

pub(crate) fn serialized_parameters_len(parameters: &[(String, String)]) -> usize {
    let mut len = 0;
    for (name, value) in parameters {
        len += 1 + name.len() + 1;
        if !value.is_empty() && value.chars().all(is_token_char) {
            len += value.len();
        } else {
            len += 2 + value.len() + value.bytes().filter(|&b| b == b'"' || b == b'\\').count();
        }
    }
    len
}

#[cfg(test)]
#[path = "../tests/common/json.rs"]
mod json;

#[cfg(test)]
mod tests {
    use super::json::{self, Json};
    use super::*;

    fn run_wpt_mime_type_tests(fixture: &str) {
        let mut count = 0;

        for test in json::parse(fixture).as_array() {
            // Strings in between test objects are section titles
            if let Json::Object(_) = test {
                let input = test.get("input").as_str();
                let expected = test.get("output");

                match parse(input) {
                    Some(mime_type) => {
                        let serialized = mime_type.to_string();
                        assert_eq!(
                            Some(serialized.as_str()),
                            expected.as_opt_str(),
                            "{input:?}"
                        );

                        // The "encoding" fields aren't in every fixture
                        if let Some(expected_encoding) = test.get_opt("encoding") {
                            let encoding = mime_type
                                .parameters
                                .iter()
                                .find(|(name, _)| name == "charset")
                                .and_then(|(_, value)| Encoding::for_label(value.as_bytes()))
                                .map(|e| e.name());
                            assert_eq!(encoding, expected_encoding.as_opt_str(), "{input:?}");
                        }
                    }
                    None => assert!(expected.is_null(), "{input:?} must not be parsed"),
                }

                count += 1;
            }
        }

        assert!(count > 0);
    }

    #[test]
    fn wpt_mime_types() {
        run_wpt_mime_type_tests(include_str!("../tests/wpt/mime-types.json"));
    }

    #[test]
    fn wpt_generated_mime_types() {
        run_wpt_mime_type_tests(include_str!("../tests/wpt/generated-mime-types.json"));
    }
}
