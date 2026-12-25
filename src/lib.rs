//! Parsing and generating `data:` URLs.
//!
//! Parsing follows the [data: URL processor] from the WHATWG Fetch Standard, which is what
//! browsers implement (RFC 2397 describes the scheme, but it's not what the web runs on).
//! The implementation is checked against the Web Platform Tests suites for data URLs,
//! forgiving base64, and MIME type parsing.
//!
//! ```
//! use dataurl::{DataEncoding, DataUrl, Escaping};
//!
//! let data_url: DataUrl = "data:,Hello,%20World!".parse()?;
//! assert_eq!(data_url.media_type(), "text/plain");
//! assert_eq!(data_url.mime_type().to_string(), "text/plain;charset=US-ASCII");
//! assert_eq!(data_url.charset(), "US-ASCII");
//! assert_eq!(data_url.data(), b"Hello, World!");
//! assert_eq!(data_url.text(), "Hello, World!");
//!
//! let mut data_url = DataUrl::new();
//! data_url.set_media_type(Some("image/png"))?;
//! data_url.set_data_encoding(DataEncoding::Base64);
//! data_url.set_data([0x89, 0x50, 0x4E, 0x47]);
//! assert_eq!(data_url.to_string(), "data:image/png;base64,iVBORw==");
//!
//! // For text, percent-encoding with minimal escaping is often much shorter than base64
//! let mut data_url = DataUrl::new();
//! data_url.set_media_type(Some("image/svg+xml"))?;
//! data_url.set_data_encoding(DataEncoding::Shortest);
//! data_url.set_escaping(Escaping::Minimal);
//! data_url.set_data(b"<svg xmlns='http://www.w3.org/2000/svg'><circle r='4'/></svg>");
//! assert_eq!(
//!     data_url.to_string(),
//!     "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg'%3E%3Ccircle r='4'/%3E%3C/svg%3E"
//! );
//! # Ok::<(), dataurl::Error>(())
//! ```
//!
//! If you only need to read data URLs, especially in `no_std` code, the [data-url] crate
//! from the Servo project is a leaner alternative; this crate is for creating and modifying them,
//! decoding text in other charsets, and detecting media types
//! (see the [comparison](https://github.com/Y2Z/dataurl#comparison-with-data-url)).
//!
//! With the `serde` feature, [`DataUrl`] and [`MimeType`] implement `Serialize` and `Deserialize`,
//! as strings.
//!
//! [data: URL processor]: https://fetch.spec.whatwg.org/#data-url-processor
//! [data-url]: https://crates.io/crates/data-url

pub mod base64;
#[cfg(feature = "detect")]
mod detect;
pub mod mime;
mod percent;
#[cfg(feature = "serde")]
mod serde_impl;

#[cfg(feature = "detect")]
pub use detect::{detect_media_type, extension_for_media_type};
pub use encoding_rs::Encoding;
pub use mime::MimeType;

use encoding_rs::{REPLACEMENT, UTF_16BE, UTF_16LE, WINDOWS_1252};
use std::borrow::Cow;
use std::fmt;
use std::io;
use std::path::Path;
use std::str::FromStr;

const DEFAULT_MEDIA_TYPE: &str = "text/plain";
const DEFAULT_CHARSET: &str = "US-ASCII";

/// Errors returned when parsing or modifying a [`DataUrl`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Error {
    /// The input doesn't start with the `data:` scheme.
    NotADataUrl,
    /// The input starts with `data:`, but isn't a valid URL (e.g. it has a malformed authority).
    InvalidUrl,
    /// There's no comma separating the metadata from the data.
    MissingComma,
    /// The data is marked as base64-encoded, but isn't valid base64.
    InvalidBase64,
    /// The media type isn't of the `type/subtype` form.
    InvalidMediaType,
    /// The media type parameter has an invalid name or value.
    InvalidParameter,
    /// The charset is unknown, or can't be used for data URLs.
    InvalidCharset,
    /// The text contains characters that the data URL's charset can't represent.
    UnencodableText,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Error::NotADataUrl => "not a data URL",
            Error::InvalidUrl => "invalid URL",
            Error::MissingComma => "data URL has no comma separating metadata from data",
            Error::InvalidBase64 => "data URL contains invalid base64",
            Error::InvalidMediaType => "invalid media type",
            Error::InvalidParameter => "invalid media type parameter",
            Error::InvalidCharset => "invalid or unsupported charset",
            Error::UnencodableText => "text can't be represented in the data URL's charset",
        })
    }
}

impl std::error::Error for Error {}

/// How the data part of a data URL gets encoded when serializing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum DataEncoding {
    /// Percent-encoding (`data:,Hello%2C%20World`), which keeps text readable.
    #[default]
    Percent,
    /// Base64 (`data:;base64,SGVsbG8sIFdvcmxk`), which is more compact for binary data.
    Base64,
    /// Whichever of the two results in a shorter data URL, given the [`Escaping`] in use.
    /// Parsing never yields this value, since a parsed data URL is either one or the other.
    Shortest,
}

/// How much of the data gets escaped when it's percent-encoded.
///
/// This setting applies only to the data portion; fragments are percent-encoded using the
/// WHATWG fragment percent-encode set.
///
/// Some characters always get escaped, whichever option is used: those that can't appear in
/// a data URL (controls, non-ASCII, `%`, `#`), those that would end or alter a double-quoted
/// HTML attribute, a CSS string, or a `<style>` or `<script>` element containing the data URL
/// (`"`, `&`, `<`, `>`, `\`), and spaces at the very end (which URL parsers strip).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum Escaping {
    /// Also escapes spaces and `'`, `(`, `)` and `` ` ``, so the data URL is safe to put in
    /// unquoted HTML attributes, unquoted CSS `url()`, or plain text.
    /// Note that commas (`,`) are not escaped, so use [`DataEncoding::Base64`] for HTML `srcset`
    /// attributes (which split candidate URLs on commas as well as whitespace).
    #[default]
    Full,
    /// Only escapes what has to be, which keeps text formats like SVG short and readable,
    /// but the result must only be used inside double quotes (an HTML attribute or a CSS string),
    /// and not in `srcset`, which splits on spaces.
    Minimal,
}

/// A parsed (or under construction) data URL.
///
/// The data is always kept as raw bytes, exactly as it was decoded or set.
/// Serializing (via [`Display`](fmt::Display), so `to_string()` or `format!`) never transcodes it;
/// use [`set_text`](DataUrl::set_text) to store text in the data URL's charset.
///
/// Equality ([`PartialEq`]) compares all stored fields, including `data_encoding`, `escaping`,
/// parameter order, and whether the default media type or charset is explicit.
#[derive(Clone, PartialEq, Eq, Hash, Default)]
pub struct DataUrl {
    media_type: Option<String>, // Lowercased type/subtype; None if omitted ("text/plain" implied)
    parameters: Vec<(String, String)>, // Media type parameters (charset, etc), names lowercased
    data_encoding: DataEncoding,
    escaping: Escaping,
    data: Vec<u8>,
    fragment: Option<String>,
}

impl fmt::Debug for DataUrl {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        // Data can be megabytes long, so only its length is shown
        f.debug_struct("DataUrl")
            .field("media_type", &self.media_type)
            .field("parameters", &self.parameters)
            .field("data_encoding", &self.data_encoding)
            .field("escaping", &self.escaping)
            .field("data", &format_args!("[{} bytes]", self.data.len()))
            .field("fragment", &self.fragment)
            .finish()
    }
}

impl DataUrl {
    /// Creates an empty data URL (`data:,`).
    pub fn new() -> DataUrl {
        DataUrl::default()
    }

    /// Creates a data URL from raw bytes and an optional media type (e.g. `Some("image/png")`).
    ///
    /// ```
    /// use dataurl::{DataEncoding, DataUrl};
    ///
    /// let url = DataUrl::from_bytes(Some("image/png"), [0x89, 0x50, 0x4E, 0x47])?
    ///     .with_data_encoding(DataEncoding::Base64);
    /// assert_eq!(url.to_string(), "data:image/png;base64,iVBORw==");
    /// # Ok::<(), dataurl::Error>(())
    /// ```
    pub fn from_bytes(
        media_type: Option<&str>,
        data: impl Into<Vec<u8>>,
    ) -> Result<DataUrl, Error> {
        let mut data_url = DataUrl::new();
        data_url.set_media_type(media_type)?;
        data_url.set_data(data);
        Ok(data_url)
    }

    /// Reads a file into a data URL, using [`DataEncoding::Shortest`].
    ///
    /// When the `detect` feature is enabled (on by default), also detects the media type
    /// from the file contents and file name.
    pub fn from_file(path: impl AsRef<Path>) -> io::Result<DataUrl> {
        let path = path.as_ref();
        let data = std::fs::read(path)?;
        let mut data_url = DataUrl::new();
        data_url.set_data_encoding(DataEncoding::Shortest);
        #[cfg(feature = "detect")]
        if let Some(media_type) =
            detect_media_type(&data, path.file_name().and_then(std::ffi::OsStr::to_str))
        {
            let _ = data_url.set_media_type(Some(media_type));
        }
        data_url.set_data(data);
        Ok(data_url)
    }

    /// Parses a data URL the way browsers do.
    ///
    /// Like URL parsers, this strips leading and trailing spaces and control characters,
    /// and ignores tabs and newlines anywhere in the input.
    ///
    /// The decoded data is never larger than the input, since both percent-encoding and base64
    /// take more characters than the bytes they represent, so untrusted input can't make parsing
    /// allocate more than a small multiple of its own size.
    pub fn parse(input: &str) -> Result<DataUrl, Error> {
        let input = input.trim_matches(|c: char| c <= ' ');

        // Avoid copying the entire input when tabs/newlines only appear in a non-hierarchical
        // base64 payload (base64::decode_forgiving already skips ASCII whitespace).
        let fast_path = input
            .get(..5)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:"))
            && !input[5..].starts_with(['/', '\t', '\n', '\r']);

        let owned_input = if !fast_path && input.contains(['\t', '\n', '\r']) {
            Some(input.replace(['\t', '\n', '\r'], ""))
        } else {
            None
        };
        let input: &str = owned_input.as_deref().unwrap_or(input);

        match input.get(..5) {
            Some(scheme) if scheme.eq_ignore_ascii_case("data:") => {}
            _ => return Err(Error::NotADataUrl),
        }

        let (rest, fragment) = match input[5..].split_once('#') {
            Some((rest, fragment)) => (
                rest,
                Some(if fast_path && fragment.contains(['\t', '\n', '\r']) {
                    fragment.replace(['\t', '\n', '\r'], "")
                } else {
                    fragment.to_string()
                }),
            ),
            None => (&input[5..], None),
        };

        // Hierarchical forms like "data://host/path" are rare, but they're valid URLs with their own rules
        let rest: Cow<str> = if rest.starts_with('/') {
            Cow::Owned(normalize_hierarchical_part(rest)?)
        } else {
            Cow::Borrowed(rest)
        };

        let (raw_meta_data, raw_encoded_data) = rest.split_once(',').ok_or(Error::MissingComma)?;
        let meta_data: Cow<str> = if fast_path && raw_meta_data.contains(['\t', '\n', '\r']) {
            Cow::Owned(raw_meta_data.replace(['\t', '\n', '\r'], ""))
        } else {
            Cow::Borrowed(raw_meta_data)
        };

        // The metadata part isn't percent-decoded, but URL parsers do percent-encode some of it
        let mut mime_type = String::with_capacity(meta_data.len());
        percent::encode_into(
            &mut mime_type,
            meta_data.as_bytes(),
            percent::in_c0_control_set,
        );
        let mut mime_type: &str = mime_type.trim_matches(|c: char| c.is_ascii_whitespace());

        let (data, data_encoding) = match strip_base64_marker(mime_type) {
            Some(stripped) => {
                mime_type = stripped;
                // Base64 rarely contains percent-encoded characters, and decode_forgiving skips
                // ASCII whitespace, so decoding can usually be done straight from the input slice
                let percent_decoded: Cow<[u8]> = if raw_encoded_data.contains('%') {
                    let clean: Cow<str> =
                        if fast_path && raw_encoded_data.contains(['\t', '\n', '\r']) {
                            Cow::Owned(raw_encoded_data.replace(['\t', '\n', '\r'], ""))
                        } else {
                            Cow::Borrowed(raw_encoded_data)
                        };
                    Cow::Owned(percent::decode(clean.as_bytes()))
                } else {
                    Cow::Borrowed(raw_encoded_data.as_bytes())
                };
                let data =
                    base64::decode_forgiving(&percent_decoded).ok_or(Error::InvalidBase64)?;
                (data, DataEncoding::Base64)
            }
            None => {
                let clean: Cow<str> = if fast_path && raw_encoded_data.contains(['\t', '\n', '\r'])
                {
                    Cow::Owned(raw_encoded_data.replace(['\t', '\n', '\r'], ""))
                } else {
                    Cow::Borrowed(raw_encoded_data)
                };
                let data = if clean.contains('%') {
                    percent::decode(clean.as_bytes())
                } else {
                    clean.into_owned().into_bytes()
                };
                (data, DataEncoding::Percent)
            }
        };

        let (media_type, parameters) = if mime_type.starts_with(';') {
            // The media type was omitted, but parameters may be present
            match mime::parse(&format!("{DEFAULT_MEDIA_TYPE}{mime_type}")) {
                // Keep it explicit if there are no parameters, otherwise it'd revert to the default charset
                Some(m) if m.parameters.is_empty() => (Some(m.essence), m.parameters),
                Some(m) => (None, m.parameters),
                None => (None, Vec::new()),
            }
        } else {
            match mime::parse(mime_type) {
                Some(m) => (Some(m.essence), m.parameters),
                None => (None, Vec::new()),
            }
        };

        Ok(DataUrl {
            media_type,
            parameters,
            data_encoding,
            escaping: Escaping::default(),
            data,
            fragment,
        })
    }

    /// Returns true if the media type isn't a textual one.
    pub fn is_binary(&self) -> bool {
        mime::is_binary_essence(self.media_type())
    }

    /// The media type's essence (`type/subtype`, lowercase), `"text/plain"` if omitted.
    pub fn media_type(&self) -> &str {
        self.media_type.as_deref().unwrap_or(DEFAULT_MEDIA_TYPE)
    }

    /// The media type's essence, `None` if omitted.
    pub fn media_type_no_default(&self) -> Option<&str> {
        self.media_type.as_deref()
    }

    /// The full MIME type including parameters, the way browsers report it,
    /// e.g. `text/plain;charset=US-ASCII` for `data:,`.
    pub fn mime_type(&self) -> MimeType {
        if self.media_type.is_none() && self.parameters.is_empty() {
            return MimeType {
                essence: DEFAULT_MEDIA_TYPE.to_string(),
                parameters: vec![("charset".to_string(), DEFAULT_CHARSET.to_string())],
            };
        }

        MimeType {
            essence: self.media_type().to_string(),
            parameters: self.parameters.clone(),
        }
    }

    /// Sets the media type and all of its parameters at once, e.g. from a `Content-Type` header,
    /// or removes both with `None`.
    ///
    /// Fails if the media type or a parameter can't be represented in a data URL
    /// (e.g. contains `#`, which starts the URL fragment; see [`set_parameter`](DataUrl::set_parameter)),
    /// in which case nothing changes.
    pub fn set_mime_type(&mut self, mime_type: Option<&MimeType>) -> Result<(), Error> {
        match mime_type {
            Some(mime_type) => {
                if mime_type.essence.contains('#') {
                    return Err(Error::InvalidMediaType);
                }
                if !mime_type.parameters.iter().all(|(name, value)| {
                    !name.contains('#') && is_representable_parameter_value(value)
                }) {
                    return Err(Error::InvalidParameter);
                }
                self.media_type = Some(mime_type.essence.clone());
                self.parameters = mime_type.parameters.clone();
            }
            None => {
                self.media_type = None;
                self.parameters.clear();
            }
        }

        Ok(())
    }

    /// Sets the media type essence (e.g. `"image/png"`), or removes it with `None`.
    /// Parameters such as charset are kept, and can't be part of the given value.
    pub fn set_media_type(&mut self, media_type: Option<&str>) -> Result<(), Error> {
        match media_type {
            Some(media_type) => {
                let (top_level_type, subtype) = media_type
                    .trim_matches(mime::is_http_whitespace)
                    .split_once('/')
                    .ok_or(Error::InvalidMediaType)?;
                if !is_representable_token(top_level_type) || !is_representable_token(subtype) {
                    return Err(Error::InvalidMediaType);
                }
                self.media_type = Some(format!("{top_level_type}/{subtype}").to_ascii_lowercase());
            }
            None => self.media_type = None,
        }

        Ok(())
    }

    /// Iterates over media type parameters as `(name, value)` pairs, in order.
    pub fn parameters(&self) -> impl Iterator<Item = (&str, &str)> {
        self.parameters
            .iter()
            .map(|(n, v)| (n.as_str(), v.as_str()))
    }

    /// Returns the value of a media type parameter (names are case-insensitive).
    pub fn parameter(&self, name: &str) -> Option<&str> {
        self.parameters
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Sets or replaces a media type parameter, or removes it with `None`.
    ///
    /// Values may contain any printable ASCII character except `,` and `#`,
    /// which can't be represented in the metadata part of a data URL.
    /// For charset, prefer [`set_charset`](DataUrl::set_charset), which validates the value.
    pub fn set_parameter(&mut self, name: &str, value: Option<&str>) -> Result<(), Error> {
        if !is_representable_token(name) {
            return Err(Error::InvalidParameter);
        }
        let name = name.to_ascii_lowercase();

        match value {
            Some(value) => {
                if !is_representable_parameter_value(value) {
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

    /// The charset parameter, `"US-ASCII"` if not present.
    pub fn charset(&self) -> &str {
        self.charset_no_default().unwrap_or(DEFAULT_CHARSET)
    }

    /// The charset parameter, `None` if not present.
    pub fn charset_no_default(&self) -> Option<&str> {
        self.parameter("charset")
    }

    /// Sets the charset parameter, or removes it with `None`.
    ///
    /// Any label from the WHATWG Encoding Standard is accepted, and gets stored as the
    /// encoding's canonical name (e.g. `"utf8"` becomes `"UTF-8"`).
    /// This only changes the label; use [`set_text`](DataUrl::set_text) to encode text in it.
    pub fn set_charset(&mut self, charset: Option<&str>) -> Result<(), Error> {
        match charset {
            Some(label) => {
                let encoding = Encoding::for_label_no_replacement(label.trim().as_bytes())
                    .ok_or(Error::InvalidCharset)?;
                self.set_parameter("charset", Some(encoding.name()))
            }
            None => self.set_parameter("charset", None),
        }
    }

    /// The encoding used for decoding and encoding text, based on the charset parameter.
    /// Missing or unknown charsets result in windows-1252, which is what `US-ASCII` maps to.
    pub fn encoding(&self) -> &'static Encoding {
        self.charset_no_default()
            .and_then(|label| Encoding::for_label(label.as_bytes()))
            .unwrap_or(WINDOWS_1252)
    }

    /// How the data gets encoded when serializing; for a parsed data URL,
    /// how it was encoded ([`Percent`](DataEncoding::Percent) or [`Base64`](DataEncoding::Base64)).
    pub fn data_encoding(&self) -> DataEncoding {
        self.data_encoding
    }

    /// Sets how the data gets encoded when serializing.
    pub fn set_data_encoding(&mut self, data_encoding: DataEncoding) {
        self.data_encoding = data_encoding;
    }

    /// How much of the data gets escaped when it's percent-encoded.
    pub fn escaping(&self) -> Escaping {
        self.escaping
    }

    /// Sets how much of the data gets escaped when it's percent-encoded.
    pub fn set_escaping(&mut self, escaping: Escaping) {
        self.escaping = escaping;
    }

    /// The raw data.
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Consumes the data URL and returns its raw data.
    pub fn into_data(self) -> Vec<u8> {
        self.data
    }

    /// Mutable access to the raw data buffer.
    pub fn data_mut(&mut self) -> &mut Vec<u8> {
        &mut self.data
    }

    /// Suggests a file extension (without the dot) for saving this data URL's payload:
    /// from its media type if known, otherwise from the data's signature, otherwise `"bin"` or `"txt"`.
    #[cfg(feature = "detect")]
    pub fn suggested_extension(&self) -> &'static str {
        extension_for_media_type(self.media_type())
            .or_else(|| detect_media_type(&self.data, None).and_then(extension_for_media_type))
            .unwrap_or(if self.is_binary() { "bin" } else { "txt" })
    }

    /// Sets the raw data, which will be serialized byte-for-byte.
    ///
    /// Passing a `Vec<u8>` (or a `String`) moves it into the data URL without copying;
    /// slices, arrays and string literals get copied.
    pub fn set_data(&mut self, data: impl Into<Vec<u8>>) {
        self.data = data.into();
    }

    /// The data decoded as text using [`encoding`](DataUrl::encoding).
    /// A byte order mark, if present, takes precedence over the charset.
    pub fn text(&self) -> Cow<'_, str> {
        self.encoding().decode(&self.data).0
    }

    /// Sets the data to the given text, encoded using [`encoding`](DataUrl::encoding).
    ///
    /// Fails if the text contains characters that can't be represented in that encoding
    /// (e.g. emoji in windows-1252, the default); set the charset to UTF-8 to store anything.
    pub fn set_text(&mut self, text: &str) -> Result<(), Error> {
        let encoding = self.encoding();

        self.data = if encoding == UTF_16LE {
            text.encode_utf16().flat_map(u16::to_le_bytes).collect()
        } else if encoding == UTF_16BE {
            text.encode_utf16().flat_map(u16::to_be_bytes).collect()
        } else if encoding == REPLACEMENT {
            return Err(Error::UnencodableText);
        } else {
            let (encoded, _, had_unmappable_characters) = encoding.encode(text);
            if had_unmappable_characters {
                return Err(Error::UnencodableText);
            }
            encoded.into_owned()
        };

        Ok(())
    }

    /// The exact length of the serialized data URL, without serializing it,
    /// e.g. for preallocating a buffer. Serialized data URLs are always ASCII,
    /// so this is both the number of bytes and of characters.
    pub fn encoded_len(&self) -> usize {
        let (_, data_len) = self.resolved_encoding(self.percent_encoding_set());
        self.metadata_len() + data_len + self.fragment_len()
    }

    /// Serializes the data URL into a preallocated `String`.
    ///
    /// Unlike `to_string()` (via [`Display`](fmt::Display)), this allocates the exact output
    /// length upfront and—for [`DataEncoding::Shortest`]—computes the encoding choice only once
    /// instead of scanning the data twice.
    ///
    /// ```
    /// use dataurl::{DataEncoding, DataUrl};
    ///
    /// let url = DataUrl::from_bytes(Some("image/png"), [0x89, 0x50, 0x4E, 0x47])?
    ///     .with_data_encoding(DataEncoding::Base64);
    /// assert_eq!(url.encode(), "data:image/png;base64,iVBORw==");
    /// # Ok::<(), dataurl::Error>(())
    /// ```
    pub fn encode(&self) -> String {
        let should_encode = self.percent_encoding_set();
        let (use_base64, data_len) = self.resolved_encoding(should_encode);
        let total_len = self.metadata_len() + data_len + self.fragment_len();

        let mut output = String::with_capacity(total_len);
        self.write_into_with(&mut output, use_base64, should_encode)
            .expect("writing to String cannot fail");
        output
    }

    /// Writes the data URL to `writer` without building it as one string first,
    /// which saves memory for large data (`to_string()` and `format!` work too).
    ///
    /// ```
    /// let mut data_url = dataurl::DataUrl::new();
    /// data_url.set_data("Hello!");
    ///
    /// let mut output: Vec<u8> = Vec::new();
    /// data_url.write_to(&mut output)?;
    /// assert_eq!(output, b"data:,Hello!");
    /// # Ok::<(), std::io::Error>(())
    /// ```
    pub fn write_to<W: io::Write>(&self, writer: W) -> io::Result<()> {
        // Adapts io::Write to fmt::Write, keeping the actual I/O error
        struct Adapter<W> {
            inner: W,
            error: Option<io::Error>,
        }

        impl<W: io::Write> fmt::Write for Adapter<W> {
            fn write_str(&mut self, s: &str) -> fmt::Result {
                self.inner.write_all(s.as_bytes()).map_err(|e| {
                    self.error = Some(e);
                    fmt::Error
                })
            }
        }

        let mut adapter = Adapter {
            inner: writer,
            error: None,
        };
        self.write_into(&mut adapter).map_err(|_| {
            adapter
                .error
                .take()
                .unwrap_or_else(|| io::Error::other("unable to write data URL"))
        })
    }

    fn write_into<W: fmt::Write>(&self, writer: &mut W) -> fmt::Result {
        let should_encode = self.percent_encoding_set();
        let (use_base64, _) = self.resolved_encoding(should_encode);
        self.write_into_with(writer, use_base64, should_encode)
    }

    fn write_into_with<W: fmt::Write>(
        &self,
        writer: &mut W,
        use_base64: bool,
        should_encode: fn(u8) -> bool,
    ) -> fmt::Result {
        writer.write_str("data:")?;
        if let Some(media_type) = &self.media_type {
            writer.write_str(media_type)?;
        }
        mime::write_parameters(writer, &self.parameters)?;

        if use_base64 {
            writer.write_str(";base64,")?;
            base64::write(writer, &self.data)?;
        } else {
            writer.write_char(',')?;
            percent::write_data(writer, &self.data, should_encode)?;
        }

        if let Some(fragment) = &self.fragment {
            writer.write_char('#')?;
            percent::write_encoded(writer, fragment.as_bytes(), percent::in_fragment_set)?;
        }

        Ok(())
    }

    fn metadata_len(&self) -> usize {
        "data:".len()
            + self.media_type.as_deref().map_or(0, str::len)
            + mime::serialized_parameters_len(&self.parameters)
    }

    fn fragment_len(&self) -> usize {
        self.fragment.as_deref().map_or(0, |f| {
            1 + percent::encoded_len(f.as_bytes(), percent::in_fragment_set)
        })
    }

    fn percent_encoding_set(&self) -> fn(u8) -> bool {
        match self.escaping {
            Escaping::Full => percent::in_data_set,
            Escaping::Minimal => percent::in_minimal_data_set,
        }
    }

    /// Returns `(use_base64, serialized_data_part_len)` including the `,` or `;base64,` prefix.
    fn resolved_encoding(&self, should_encode: fn(u8) -> bool) -> (bool, usize) {
        match self.data_encoding {
            DataEncoding::Percent => (
                false,
                ",".len() + percent::encoded_length(&self.data, should_encode),
            ),
            DataEncoding::Base64 => (
                true,
                ";base64,".len() + base64::encoded_length(self.data.len()),
            ),
            DataEncoding::Shortest => {
                let base64_len = ";base64,".len() + base64::encoded_length(self.data.len());
                let percent_len = ",".len() + percent::encoded_length(&self.data, should_encode);
                if base64_len < percent_len {
                    (true, base64_len)
                } else {
                    (false, percent_len)
                }
            }
        }
    }

    /// The fragment (the part after `#`), `None` if absent.
    pub fn fragment(&self) -> Option<&str> {
        self.fragment.as_deref()
    }

    /// Sets the fragment, or removes it with `None`.
    pub fn set_fragment(&mut self, fragment: Option<&str>) {
        self.fragment = fragment.map(str::to_string);
    }

    /// Builder-style version of [`set_media_type`](DataUrl::set_media_type).
    pub fn with_media_type(mut self, media_type: Option<&str>) -> Result<Self, Error> {
        self.set_media_type(media_type)?;
        Ok(self)
    }

    /// Builder-style version of [`set_mime_type`](DataUrl::set_mime_type).
    pub fn with_mime_type(mut self, mime_type: Option<&MimeType>) -> Result<Self, Error> {
        self.set_mime_type(mime_type)?;
        Ok(self)
    }

    /// Builder-style version of [`set_parameter`](DataUrl::set_parameter).
    pub fn with_parameter(mut self, name: &str, value: Option<&str>) -> Result<Self, Error> {
        self.set_parameter(name, value)?;
        Ok(self)
    }

    /// Builder-style version of [`set_charset`](DataUrl::set_charset).
    pub fn with_charset(mut self, charset: Option<&str>) -> Result<Self, Error> {
        self.set_charset(charset)?;
        Ok(self)
    }

    /// Builder-style version of [`set_data_encoding`](DataUrl::set_data_encoding).
    pub fn with_data_encoding(mut self, data_encoding: DataEncoding) -> Self {
        self.set_data_encoding(data_encoding);
        self
    }

    /// Builder-style version of [`set_escaping`](DataUrl::set_escaping).
    pub fn with_escaping(mut self, escaping: Escaping) -> Self {
        self.set_escaping(escaping);
        self
    }

    /// Builder-style version of [`set_data`](DataUrl::set_data).
    pub fn with_data(mut self, data: impl Into<Vec<u8>>) -> Self {
        self.set_data(data);
        self
    }

    /// Builder-style version of [`set_text`](DataUrl::set_text).
    pub fn with_text(mut self, text: &str) -> Result<Self, Error> {
        self.set_text(text)?;
        Ok(self)
    }

    /// Builder-style version of [`set_fragment`](DataUrl::set_fragment).
    pub fn with_fragment(mut self, fragment: Option<&str>) -> Self {
        self.set_fragment(fragment);
        self
    }
}

impl fmt::Display for DataUrl {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.write_into(f)
    }
}

impl FromStr for DataUrl {
    type Err = Error;

    fn from_str(input: &str) -> Result<DataUrl, Error> {
        DataUrl::parse(input)
    }
}

impl TryFrom<&str> for DataUrl {
    type Error = Error;

    fn try_from(input: &str) -> Result<DataUrl, Error> {
        DataUrl::parse(input)
    }
}

/// Whether a MIME token (type, subtype, or parameter name) can be put in the metadata part of a
/// data URL: an HTTP token without `#` (which would start the URL fragment).
fn is_representable_token(token: &str) -> bool {
    mime::is_valid_essence(token) && !token.contains('#')
}

/// Whether a parameter value can be put in the metadata part of a data URL as is:
/// printable ASCII, except for "," (which ends the metadata) and "#" (which starts the fragment).
fn is_representable_parameter_value(value: &str) -> bool {
    value
        .bytes()
        .all(|b| matches!(b, b' '..=b'~') && b != b',' && b != b'#')
}

/// If the metadata ends with ";base64" (optionally with spaces after the semicolon),
/// returns the metadata without it.
fn strip_base64_marker(mime_type: &str) -> Option<&str> {
    let split_at = mime_type.len().checked_sub(6)?;
    if !mime_type.is_char_boundary(split_at) {
        return None;
    }
    let (head, tail) = mime_type.split_at(split_at);

    if !tail.eq_ignore_ascii_case("base64") {
        return None;
    }

    head.trim_end_matches(' ').strip_suffix(';')
}

/// Normalizes the part of a data URL that comes after "data:" when it starts with "/",
/// which makes it a hierarchical URL (with an optional authority) instead of an opaque one.
/// Returns what URL serializers would produce for it, minus the scheme and fragment.
fn normalize_hierarchical_part(input: &str) -> Result<String, Error> {
    let mut output = String::with_capacity(input.len());
    let mut rest = input;

    if let Some(after_slashes) = input.strip_prefix("//") {
        let authority_end = after_slashes
            .find(['/', '?'])
            .unwrap_or(after_slashes.len());
        let authority = &after_slashes[..authority_end];
        rest = &after_slashes[authority_end..];

        let (userinfo, host_and_port) = match authority.rsplit_once('@') {
            Some((userinfo, host_and_port)) => (Some(userinfo), host_and_port),
            None => (None, authority),
        };

        let (host, port) = match host_and_port.strip_prefix('[') {
            // IPv6 address
            Some(after_bracket) => {
                let end = after_bracket.find(']').ok_or(Error::InvalidUrl)?;
                let address = &after_bracket[..end];
                if address.parse::<std::net::Ipv6Addr>().is_err() {
                    return Err(Error::InvalidUrl);
                }
                let after = &after_bracket[end + 1..];
                let port = match after.strip_prefix(':') {
                    Some(port) => port,
                    None if after.is_empty() => "",
                    None => return Err(Error::InvalidUrl),
                };
                (&host_and_port[..end + 2], port)
            }
            None => {
                let (host, port) = host_and_port.split_once(':').unwrap_or((host_and_port, ""));
                if host.contains(['\0', ' ', '<', '>', '@', '[', '\\', ']', '^', '|']) {
                    return Err(Error::InvalidUrl);
                }
                (host, port)
            }
        };

        let port_is_valid = port.is_empty()
            || (port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok());
        if !port_is_valid || (host.is_empty() && (userinfo.is_some() || !port.is_empty())) {
            return Err(Error::InvalidUrl);
        }

        output.push_str("//");
        if let Some(userinfo) = userinfo.filter(|u| !u.is_empty()) {
            output.push_str(userinfo);
            output.push('@');
        }
        output.push_str(host);
        if !port.is_empty() {
            output.push(':');
            output.push_str(port);
        }
    }

    // Resolve "." and ".." path segments
    let (path, query) = rest.split_at(rest.find('?').unwrap_or(rest.len()));
    if let Some(path) = path.strip_prefix('/') {
        let is_single_dot = |s: &str| s == "." || s.eq_ignore_ascii_case("%2e");
        let is_double_dot = |s: &str| {
            s == ".."
                || s.eq_ignore_ascii_case(".%2e")
                || s.eq_ignore_ascii_case("%2e.")
                || s.eq_ignore_ascii_case("%2e%2e")
        };

        let segments: Vec<&str> = path.split('/').collect();
        let mut resolved: Vec<&str> = Vec::with_capacity(segments.len());
        for (i, segment) in segments.iter().enumerate() {
            let is_last = i == segments.len() - 1;
            if is_double_dot(segment) {
                resolved.pop();
                if is_last {
                    resolved.push("");
                }
            } else if is_single_dot(segment) {
                if is_last {
                    resolved.push("");
                }
            } else {
                resolved.push(segment);
            }
        }

        for segment in resolved {
            output.push('/');
            output.push_str(segment);
        }
    }
    output.push_str(query);

    Ok(output)
}
