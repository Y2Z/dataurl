use dataurl::{detect_media_type, DataEncoding, DataUrl, Escaping};
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::path::Path;
use std::process::exit;

const NAME: &str = env!("CARGO_PKG_NAME");
const VERSION: &str = env!("CARGO_PKG_VERSION");

fn usage() -> String {
    format!("Usage: {NAME} [OPTIONS] [INPUT]")
}

fn help() -> String {
    format!(
        "{NAME} {VERSION}
{description}

{usage}

Arguments:
  [INPUT]  Text to encode, or data URL to decode (read from STDIN if omitted)

Options:
  -b, --base64                Encode data using base64
  -s, --shortest              Use base64 or percent-encoding, whichever is shorter
  -m, --minimal               Only escape what has to be when percent-encoding
                              (for double-quoted HTML attributes and CSS strings)
  -c, --charset <CHARSET>     Set charset (INPUT text gets converted to it)
  -f, --fragment <FRAGMENT>   Append URL fragment
  -t, --media-type <TYPE>     Set media type (detected for files and STDIN if omitted)
  -i, --input-file <FILE>     Read input from FILE (\"-\" for STDIN); can be given
                              several times, for one data URL per line
  -o, --output-file <FILE>    Write output to FILE (\"-\" for STDOUT)
      --size                  Print the lengths of the percent-encoded and base64-encoded
                              data URLs instead (followed by the file name, if any)
  -d, --decode                Decode a data URL and output its data
  -O, --output-dir <DIR>      Decode into files in DIR, named after the input files,
                              with extensions matching their media types (supports
                              multiple newline-separated data URLs per input)
  -h, --help                  Print help
  -V, --version               Print version
",
        description = env!("CARGO_PKG_DESCRIPTION"),
        usage = usage(),
    )
}

fn fail(message: &str) -> ! {
    eprintln!("error: {message}");
    exit(1);
}

fn fail_with_usage(message: &str) -> ! {
    eprintln!(
        "error: {message}\n\n{}\n\nFor more information, try '--help'.",
        usage()
    );
    exit(2);
}

#[derive(Default)]
struct Options {
    base64: bool,
    shortest: bool,
    minimal: bool,
    size: bool,
    charset: Option<String>,
    decode: bool,
    fragment: Option<String>,
    input_files: Vec<OsString>,
    output_file: Option<OsString>,
    output_dir: Option<OsString>,
    media_type: Option<String>,
    input: Option<String>,
}

/// Slices an `OsStr` after an ASCII prefix, preserving any non-UTF-8 bytes/code units.
fn slice_os_str_from(s: &OsStr, ascii_prefix_len: usize) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        OsString::from(OsStr::from_bytes(&s.as_bytes()[ascii_prefix_len..]))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        let wide: Vec<u16> = s.encode_wide().skip(ascii_prefix_len).collect();
        OsString::from_wide(&wide)
    }
    #[cfg(not(any(unix, windows)))]
    {
        OsString::from(&s.to_string_lossy()[ascii_prefix_len..])
    }
}

fn parse_args(mut args: impl Iterator<Item = OsString>) -> Options {
    let mut options = Options::default();
    let mut only_positional = false;

    fn into_string(value: OsString) -> String {
        value
            .into_string()
            .unwrap_or_else(|_| fail("Argument is not valid UTF-8"))
    }

    while let Some(arg) = args.next() {
        let arg_str = arg.to_string_lossy().into_owned();

        if only_positional || arg_str == "-" || !arg_str.starts_with('-') {
            if options.input.is_some() {
                fail_with_usage(&format!("unexpected argument '{arg_str}'"));
            }
            options.input = Some(into_string(arg));
            continue;
        }

        if arg_str == "--" {
            only_positional = true;
            continue;
        }

        // Long options: "--option value" or "--option=value"
        if arg_str.starts_with("--") {
            let (flag, inline_offset) = match arg_str.split_once('=') {
                Some((flag, _)) => (flag, Some(flag.len() + 1)),
                None => (arg_str.as_str(), None),
            };

            let mut value = |name: &str| -> OsString {
                match inline_offset {
                    Some(offset) => slice_os_str_from(&arg, offset),
                    None => args.next().unwrap_or_else(|| {
                        fail_with_usage(&format!("a value is required for '{name}'"))
                    }),
                }
            };

            match flag {
                "--base64" | "--shortest" | "--minimal" | "--size" | "--decode" | "--help"
                | "--version"
                    if inline_offset.is_some() =>
                {
                    fail_with_usage(&format!("unexpected value for '{flag}'"))
                }
                "--base64" => options.base64 = true,
                "--shortest" => options.shortest = true,
                "--minimal" => options.minimal = true,
                "--size" => options.size = true,
                "--decode" => options.decode = true,
                "--help" => {
                    print!("{}", help());
                    exit(0);
                }
                "--version" => {
                    println!("{NAME} {VERSION}");
                    exit(0);
                }
                "--charset" => options.charset = Some(into_string(value("--charset"))),
                "--fragment" => options.fragment = Some(into_string(value("--fragment"))),
                "--input-file" => options.input_files.push(value("--input-file")),
                "--output-file" => options.output_file = Some(value("--output-file")),
                "--output-dir" => options.output_dir = Some(value("--output-dir")),
                "--media-type" => options.media_type = Some(into_string(value("--media-type"))),
                _ => fail_with_usage(&format!("unexpected argument '{arg_str}'")),
            }
            continue;
        }

        // Short options: "-b", "-sm", "-o value", "-ovalue", "-di file"
        let mut offset = 1;
        for c in arg_str[1..].chars() {
            let mut value = |name: &str, after_flag: usize| -> OsString {
                if after_flag < arg_str.len() {
                    slice_os_str_from(&arg, after_flag)
                } else {
                    args.next().unwrap_or_else(|| {
                        fail_with_usage(&format!("a value is required for '{name}'"))
                    })
                }
            };

            match c {
                'b' => options.base64 = true,
                's' => options.shortest = true,
                'm' => options.minimal = true,
                'd' => options.decode = true,
                'h' => {
                    print!("{}", help());
                    exit(0);
                }
                'V' => {
                    println!("{NAME} {VERSION}");
                    exit(0);
                }
                'c' => {
                    options.charset = Some(into_string(value("--charset", offset + 1)));
                    break;
                }
                'f' => {
                    options.fragment = Some(into_string(value("--fragment", offset + 1)));
                    break;
                }
                'i' => {
                    options.input_files.push(value("--input-file", offset + 1));
                    break;
                }
                'o' => {
                    options.output_file = Some(value("--output-file", offset + 1));
                    break;
                }
                'O' => {
                    options.output_dir = Some(value("--output-dir", offset + 1));
                    break;
                }
                't' => {
                    options.media_type = Some(into_string(value("--media-type", offset + 1)));
                    break;
                }
                _ => fail_with_usage(&format!("unexpected argument '-{c}'")),
            }
            offset += c.len_utf8();
        }
    }

    options
}

fn write_output(
    output_file: &Option<OsString>,
    write: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) {
    let result = match output_file {
        Some(path) => fs::File::create(path)
            .and_then(|file| {
                let mut writer = io::BufWriter::new(file);
                write(&mut writer)?;
                writer.flush()
            })
            .map_err(|e| (e, path.to_string_lossy())),
        None => {
            let mut stdout = io::stdout().lock();
            match write(&mut stdout).and_then(|_| stdout.flush()) {
                // Being piped into something like `head` is not an error
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
                result => result.map_err(|e| (e, "STDOUT".into())),
            }
        }
    };

    if let Err((e, destination)) = result {
        fail(&format!("Unable to write to '{destination}': {e}"));
    }
}

/// Where a piece of input comes from
enum Source {
    Argument(String),
    File(OsString),
    Stdin,
}

impl Source {
    fn read(&self) -> Result<Vec<u8>, String> {
        match self {
            Source::Argument(text) => Ok(text.as_bytes().to_vec()),
            Source::File(path) => fs::read(path).map_err(|e| {
                format!(
                    "Unable to read input file '{}': {e}",
                    path.to_string_lossy()
                )
            }),
            Source::Stdin => {
                let mut buffer: Vec<u8> = Vec::new();
                io::stdin()
                    .lock()
                    .read_to_end(&mut buffer)
                    .map_err(|e| format!("Unable to read STDIN: {e}"))?;
                Ok(buffer)
            }
        }
    }

    /// The file name (without directories), used for detecting media types
    fn file_name(&self) -> Option<&str> {
        match self {
            Source::File(path) => Path::new(path).file_name()?.to_str(),
            _ => None,
        }
    }

    /// The file name without its extension, used for naming decoded files
    fn file_stem(&self) -> String {
        match self {
            Source::File(path) => Path::new(path)
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_else(|| "data".to_string()),
            _ => "data".to_string(),
        }
    }
}

fn sources(options: &mut Options) -> Vec<Source> {
    if let Some(text) = options.input.take() {
        if !options.input_files.is_empty() {
            fail("Both file and argument inputs provided");
        }
        return vec![Source::Argument(text)];
    }

    if options.input_files.is_empty() {
        return vec![Source::Stdin];
    }

    let sources: Vec<Source> = options
        .input_files
        .drain(..)
        // "-" means STDIN, same as not specifying the option at all
        .map(|path| match path == "-" {
            true => Source::Stdin,
            false => Source::File(path),
        })
        .collect();

    if sources
        .iter()
        .filter(|s| matches!(s, Source::Stdin))
        .count()
        > 1
    {
        fail_with_usage("STDIN can only be read once");
    }

    sources
}

fn encode(options: &Options, source: &Source, input: Vec<u8>) -> DataUrl {
    let mut data_url = DataUrl::new();

    if options.base64 {
        data_url.set_data_encoding(DataEncoding::Base64);
    } else if options.shortest {
        data_url.set_data_encoding(DataEncoding::Shortest);
    }

    if options.minimal {
        data_url.set_escaping(Escaping::Minimal);
    }

    if let Some(media_type) = &options.media_type {
        data_url
            .set_media_type(Some(media_type))
            .unwrap_or_else(|_| fail(&format!("Invalid media type '{media_type}'")));
    } else if !matches!(source, Source::Argument(_)) {
        // Files and STDIN get their media type detected (text given as an argument has none)
        if let Some(media_type) = detect_media_type(&input, source.file_name()) {
            data_url.set_media_type(Some(media_type)).unwrap();
        }
    }

    match (&options.charset, source) {
        (Some(charset), source) => {
            data_url
                .set_charset(Some(charset))
                .unwrap_or_else(|_| fail(&format!("Invalid encoding '{charset}'")));

            match source {
                // Text given as an argument is UTF-8, so it gets converted to the charset
                Source::Argument(text) => data_url.set_text(text).unwrap_or_else(|_| {
                    fail(&format!(
                        "Input text can't be represented in {}",
                        data_url.charset()
                    ))
                }),
                // Files and STDIN are taken as-is
                _ => data_url.set_data(input),
            }
        }
        (None, Source::Argument(text)) => {
            if !text.is_ascii() {
                data_url.set_charset(Some("UTF-8")).unwrap();
            }
            data_url.set_data(input);
        }
        (None, _) => data_url.set_data(input),
    }

    if let Some(fragment) = &options.fragment {
        data_url.set_fragment(Some(fragment));
    }

    data_url
}

/// Picks a file name that hasn't been used yet in this run: "name.ext", "name-2.ext", …
fn unique_file_name(stem: &str, extension: &str, used: &mut HashSet<String>) -> String {
    // Files like "logo.png.txt" become "logo.png" rather than "logo.png.png"
    let suffix = format!(".{extension}");
    let stem = match stem.len() > suffix.len()
        && stem.to_ascii_lowercase().ends_with(&suffix)
        && stem.is_char_boundary(stem.len() - suffix.len())
    {
        true => &stem[..stem.len() - suffix.len()],
        false => stem,
    };

    let mut name = format!("{stem}.{extension}");
    let mut number = 2;
    // Compare case-insensitively so names don't collide on macOS/Windows filesystems
    while !used.insert(name.to_lowercase()) {
        name = format!("{stem}-{number}.{extension}");
        number += 1;
    }
    name
}

fn looks_like_data_url(line: &str) -> bool {
    line.trim_start_matches(|c: char| c <= ' ')
        .get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:"))
}

fn read_utf8(source: &Source) -> String {
    let input = source.read().unwrap_or_else(|message| fail(&message));
    String::from_utf8(input).unwrap_or_else(|_| match source {
        Source::File(path) => fail(&format!(
            "{}: input is not valid UTF-8",
            path.to_string_lossy()
        )),
        _ => fail("input is not valid UTF-8"),
    })
}

fn decode(source: &Source) -> DataUrl {
    let input = read_utf8(source);
    DataUrl::parse(&input).unwrap_or_else(|e| match source {
        Source::File(path) => fail(&format!("{}: {e}", path.to_string_lossy())),
        _ => fail(&e.to_string()),
    })
}

fn decode_all(source: &Source) -> Vec<DataUrl> {
    let input = read_utf8(source);
    let non_empty_lines: Vec<(usize, &str)> = input
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim_matches(|c: char| c <= ' ').is_empty())
        .collect();

    // If multiple non-empty lines each start with "data:", decode one data URL per line
    // (matching multi-file encode output); otherwise parse as a single wrapped data URL.
    if non_empty_lines.len() > 1
        && non_empty_lines
            .iter()
            .all(|(_, line)| looks_like_data_url(line))
    {
        non_empty_lines
            .into_iter()
            .map(|(line_idx, line)| {
                DataUrl::parse(line).unwrap_or_else(|e| match source {
                    Source::File(path) => fail(&format!(
                        "{}:{}: {e}",
                        path.to_string_lossy(),
                        line_idx + 1
                    )),
                    _ => fail(&format!("line {}: {e}", line_idx + 1)),
                })
            })
            .collect()
    } else {
        vec![DataUrl::parse(&input).unwrap_or_else(|e| match source {
            Source::File(path) => fail(&format!("{}: {e}", path.to_string_lossy())),
            _ => fail(&e.to_string()),
        })]
    }
}

fn main() {
    let mut options = parse_args(std::env::args_os().skip(1));

    // "-" means STDOUT, same as not specifying the option at all
    options.output_file = options.output_file.filter(|path| path != "-");

    if options.base64 && options.shortest {
        fail_with_usage("'--base64' and '--shortest' can't be used together");
    }
    if options.decode {
        for (present, name) in [
            (options.size, "--size"),
            (options.base64, "--base64"),
            (options.shortest, "--shortest"),
            (options.minimal, "--minimal"),
            (options.media_type.is_some(), "--media-type"),
            (options.charset.is_some(), "--charset"),
            (options.fragment.is_some(), "--fragment"),
        ] {
            if present {
                fail_with_usage(&format!("'{name}' can't be used together with '--decode'"));
            }
        }
    }
    if options.size {
        if options.base64 {
            fail_with_usage("'--base64' can't be used together with '--size'");
        }
        if options.shortest {
            fail_with_usage("'--shortest' can't be used together with '--size'");
        }
    }
    if options.output_dir.is_some() && !options.decode {
        fail_with_usage("'--output-dir' only works together with '--decode'");
    }
    if options.output_dir.is_some() && options.output_file.is_some() {
        fail_with_usage("'--output-file' and '--output-dir' can't be used together");
    }

    let sources = sources(&mut options);

    if let Some(output_dir) = &options.output_dir {
        let output_dir = Path::new(output_dir);
        fs::create_dir_all(output_dir).unwrap_or_else(|e| {
            fail(&format!(
                "Unable to create directory '{}': {e}",
                output_dir.display()
            ))
        });

        let mut used_names = HashSet::new();
        for source in &sources {
            for data_url in decode_all(source) {
                let name = unique_file_name(
                    &source.file_stem(),
                    data_url.suggested_extension(),
                    &mut used_names,
                );
                let path = output_dir.join(name);
                fs::write(&path, data_url.data()).unwrap_or_else(|e| {
                    fail(&format!("Unable to write to '{}': {e}", path.display()))
                });
                // Report what got written where, which matters since the names are picked automatically
                write_output(&None, |writer| writeln!(writer, "{}", path.display()));
            }
        }
    } else if options.decode {
        if sources.len() > 1 {
            fail_with_usage("decoding more than one input needs '--output-dir'");
        }
        let data_url = decode(&sources[0]);

        if options.output_file.is_none() && io::stdout().is_terminal() && !data_url.is_binary() {
            // Text printed into a terminal gets converted from the data URL's charset
            // TODO: check the terminal's encoding instead of assuming it's UTF-8
            write_output(&None, |writer| writer.write_all(data_url.text().as_bytes()));
        } else {
            write_output(&options.output_file, |writer| {
                writer.write_all(data_url.data())
            });
        }
    } else {
        if let Some(media_type) = &options.media_type {
            DataUrl::new()
                .set_media_type(Some(media_type))
                .unwrap_or_else(|_| fail(&format!("Invalid media type '{media_type}'")));
        }
        if let Some(charset) = &options.charset {
            DataUrl::new()
                .set_charset(Some(charset))
                .unwrap_or_else(|_| fail(&format!("Invalid encoding '{charset}'")));
        }

        // Open the output file lazily after the first input is read and encoded,
        // so errors (or passing the same path to -i and -o) don't truncate it first.
        let mut output: Option<io::BufWriter<fs::File>> = None;
        for source in &sources {
            let input = source.read().unwrap_or_else(|message| {
                if let Some(writer) = output.as_mut() {
                    let _ = writer.flush();
                }
                fail(&message)
            });
            let mut data_url = encode(&options, source, input);

            let write_entry = |writer: &mut dyn Write| -> io::Result<()> {
                if options.size {
                    data_url.set_data_encoding(DataEncoding::Percent);
                    let percent_encoded_length = data_url.encoded_len();
                    data_url.set_data_encoding(DataEncoding::Base64);
                    let base64_encoded_length = data_url.encoded_len();
                    write!(writer, "{percent_encoded_length}\t{base64_encoded_length}")?;
                    if let Source::File(path) = source {
                        write!(writer, "\t{}", path.to_string_lossy())?;
                    }
                    writeln!(writer)
                } else {
                    data_url.write_to(&mut *writer)?;
                    writer.write_all(b"\n")
                }
            };

            match &options.output_file {
                Some(path) => {
                    if output.is_none() {
                        let file = fs::File::create(path).unwrap_or_else(|e| {
                            fail(&format!(
                                "Unable to write to '{}': {e}",
                                path.to_string_lossy()
                            ))
                        });
                        output = Some(io::BufWriter::new(file));
                    }
                    let writer = output.as_mut().unwrap();
                    if let Err(e) = write_entry(writer) {
                        fail(&format!(
                            "Unable to write to '{}': {e}",
                            path.to_string_lossy()
                        ));
                    }
                }
                None => write_output(&None, write_entry),
            }
        }
        if let (Some(mut writer), Some(path)) = (output, &options.output_file) {
            if let Err(e) = writer.flush() {
                fail(&format!(
                    "Unable to write to '{}': {e}",
                    path.to_string_lossy()
                ));
            }
        }
    }
}
