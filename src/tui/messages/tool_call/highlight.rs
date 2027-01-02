//! Syntax highlighting for `read` and `write` tool cards.
//!
//! Detects a language from a file path and tokenizes content into styled
//! lines. Detection is path-only (extension or special filename); an
//! undetected path returns `None` and the caller falls back to plain
//! rendering. Token classes map onto existing semantic [`Theme`] fields —
//! no theme change, no new dependency.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::tui::theme::Theme;

/// A supported language family for syntax highlighting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Language {
    Rust,
    Python,
    /// JavaScript and TypeScript, including JSX/TSX.
    JavaScript,
    /// Shell scripts (sh, bash, zsh, ksh).
    Shell,
    Json,
    Toml,
    Yaml,
    /// C and C++.
    C,
    Java,
    Html,
    Css,
}

/// Detect a language from a file path.
///
/// Checks a small special-filename table first (`Dockerfile`, `Makefile`,
/// `Cargo.toml`, shell rc files), then the extension, case-insensitively.
/// Returns `None` for anything unrecognized — the caller's fallback signal.
#[must_use]
pub(crate) fn detect_language(path: &str) -> Option<Language> {
    let name = path.rsplit(['/', '\\']).next()?;
    match name {
        // Shell-heavy formats: Dockerfile instructions and Makefile recipes
        // are shell commands, so the shell keyword set fits both.
        "Dockerfile" | "Makefile" | "GNUmakefile" => return Some(Language::Shell),
        "Cargo.toml" => return Some(Language::Toml),
        ".bashrc" | ".zshrc" | ".profile" => return Some(Language::Shell),
        _ => {}
    }
    if name.starts_with("Dockerfile.") {
        return Some(Language::Shell);
    }
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "rs" => Language::Rust,
        "py" | "pyi" => Language::Python,
        "js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx" => Language::JavaScript,
        "sh" | "bash" | "zsh" | "ksh" => Language::Shell,
        "json" | "jsonc" => Language::Json,
        "toml" => Language::Toml,
        "yaml" | "yml" => Language::Yaml,
        "c" | "h" | "cpp" | "cxx" | "cc" | "hpp" | "hh" | "hxx" => Language::C,
        "java" => Language::Java,
        "html" | "htm" => Language::Html,
        "css" => Language::Css,
        _ => return None,
    })
}

/// Highlight `lines` for `language`, returning one styled line per input line.
///
/// Stateful across lines: block comments and multi-line strings (Python and
/// TOML triple quotes, JS template literals) stay correct when they span
/// lines. The scan is total — every input character lands in exactly one
/// span, in order — and unterminated constructs run to end of input.
#[must_use]
pub(crate) fn highlight_lines(
    lines: &[String],
    language: Language,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let spec = spec_for(language);
    let mut scanner = Scanner::new(spec);
    lines
        .iter()
        .map(|line| {
            let spans = scanner
                .scan_line(&line.chars().collect::<Vec<_>>())
                .into_iter()
                .map(|(class, text)| Span::styled(text, token_style(class, theme)))
                .collect::<Vec<_>>();
            Line::from(spans)
        })
        .collect()
}

/// Highlight pre-split `lines` for the language detected from `path`.
///
/// Returns `None` when no language is detected — the fallback signal shared
/// by the `read` and `write` cards.
#[must_use]
pub(crate) fn styled_lines(
    path: &str,
    lines: Vec<String>,
    theme: &Theme,
) -> Option<Vec<Line<'static>>> {
    let language = detect_language(path)?;
    Some(highlight_lines(&lines, language, theme))
}

/// The five token classes the tokenizer produces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TokenClass {
    Keyword,
    String,
    Comment,
    Number,
    Plain,
}

/// Map a token class onto an existing semantic theme style.
#[must_use]
pub(crate) fn token_style(class: TokenClass, theme: &Theme) -> Style {
    match class {
        TokenClass::Keyword => theme.accent_style(),
        TokenClass::String => theme.success_style(),
        TokenClass::Comment => theme.text_dim_style().add_modifier(Modifier::ITALIC),
        TokenClass::Number => theme.warning_style(),
        TokenClass::Plain => theme.tool_content_style(),
    }
}

/// Per-language tokenizer configuration: keyword set, comment markers,
/// multi-line string delimiters, and small quirks.
#[expect(
    clippy::struct_excessive_bools,
    reason = "per-language quirks are independent flags"
)]
struct LangSpec {
    keywords: &'static [&'static str],
    line_comment: Option<&'static str>,
    block_comment: Option<(&'static str, &'static str)>,
    /// Multi-line string delimiters (triple quotes, template literals).
    multiline_delims: &'static [&'static str],
    /// Backslash escapes inside single-quoted strings.
    escape_in_single: bool,
    /// Highlight `<tag>` names as keywords (HTML).
    html_tags: bool,
    /// Highlight `[section]` headers as keywords (TOML).
    toml_section: bool,
    /// Keyword lookup is case-insensitive (YAML booleans).
    keywords_case_insensitive: bool,
    /// Rust-only quirks: raw strings (`r#".."#`) and char literals (`'x'`).
    rust_quirks: bool,
    /// Block comments nest (`/* /* */ */`) — Rust only.
    nested_block_comments: bool,
    /// `#` is a comment only at a word boundary (shell), not mid-word.
    comment_needs_boundary: bool,
}

fn spec_for(language: Language) -> &'static LangSpec {
    match language {
        Language::Rust => &RUST_SPEC,
        Language::Python => &PYTHON_SPEC,
        Language::JavaScript => &JS_SPEC,
        Language::Shell => &SHELL_SPEC,
        Language::Json => &JSON_SPEC,
        Language::Toml => &TOML_SPEC,
        Language::Yaml => &YAML_SPEC,
        Language::C => &C_SPEC,
        Language::Java => &JAVA_SPEC,
        Language::Html => &HTML_SPEC,
        Language::Css => &CSS_SPEC,
    }
}

static RUST_SPEC: LangSpec = LangSpec {
    keywords: &[
        "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
        "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move",
        "mut", "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait",
        "true", "type", "unsafe", "use", "where", "while",
    ],
    line_comment: Some("//"),
    block_comment: Some(("/*", "*/")),
    multiline_delims: &[],
    escape_in_single: true,
    html_tags: false,
    toml_section: false,
    keywords_case_insensitive: false,

    rust_quirks: true,

    nested_block_comments: true,
    comment_needs_boundary: false,
};

static PYTHON_SPEC: LangSpec = LangSpec {
    keywords: &[
        "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del",
        "elif", "else", "except", "False", "finally", "for", "from", "global", "if", "import",
        "in", "is", "lambda", "None", "nonlocal", "not", "or", "pass", "raise", "return", "True",
        "try", "while", "with", "yield", "match", "case",
    ],
    line_comment: Some("#"),
    block_comment: None,
    multiline_delims: &["\"\"\"", "'''"],
    escape_in_single: true,
    html_tags: false,
    toml_section: false,
    keywords_case_insensitive: false,

    rust_quirks: false,

    nested_block_comments: false,
    comment_needs_boundary: false,
};

static JS_SPEC: LangSpec = LangSpec {
    keywords: &[
        "const",
        "let",
        "var",
        "function",
        "return",
        "if",
        "else",
        "for",
        "while",
        "do",
        "switch",
        "case",
        "default",
        "break",
        "continue",
        "new",
        "class",
        "extends",
        "super",
        "this",
        "try",
        "catch",
        "finally",
        "throw",
        "import",
        "export",
        "from",
        "async",
        "await",
        "of",
        "in",
        "typeof",
        "instanceof",
        "delete",
        "void",
        "yield",
        "static",
        "get",
        "set",
        "true",
        "false",
        "null",
        "undefined",
        "interface",
        "type",
        "enum",
        "namespace",
        "declare",
        "readonly",
        "abstract",
        "implements",
        "private",
        "public",
        "protected",
        "keyof",
        "as",
        "is",
        "satisfies",
        "infer",
        "never",
        "any",
        "unknown",
        "string",
        "number",
        "boolean",
        "object",
        "symbol",
        "bigint",
    ],
    line_comment: Some("//"),
    block_comment: Some(("/*", "*/")),
    multiline_delims: &["`"],
    escape_in_single: true,
    html_tags: false,
    toml_section: false,
    keywords_case_insensitive: false,

    rust_quirks: false,

    nested_block_comments: false,
    comment_needs_boundary: false,
};

static SHELL_SPEC: LangSpec = LangSpec {
    keywords: &[
        "if",
        "then",
        "else",
        "elif",
        "fi",
        "for",
        "while",
        "do",
        "done",
        "case",
        "esac",
        "in",
        "function",
        "echo",
        "export",
        "local",
        "return",
        "set",
        "unset",
        "source",
        "cd",
        "exit",
        "break",
        "continue",
        "readonly",
        "declare",
        "typeset",
        "select",
        "time",
        "until",
        "FROM",
        "RUN",
        "COPY",
        "ADD",
        "CMD",
        "ENTRYPOINT",
        "ENV",
        "WORKDIR",
        "EXPOSE",
        "ARG",
        "LABEL",
    ],
    line_comment: Some("#"),
    block_comment: None,
    multiline_delims: &[],
    escape_in_single: false,
    html_tags: false,
    toml_section: false,
    keywords_case_insensitive: false,

    rust_quirks: false,

    nested_block_comments: false,
    comment_needs_boundary: true,
};

static JSON_SPEC: LangSpec = LangSpec {
    keywords: &["true", "false", "null"],
    line_comment: None,
    block_comment: None,
    multiline_delims: &[],
    escape_in_single: true,
    html_tags: false,
    toml_section: false,
    keywords_case_insensitive: false,

    rust_quirks: false,

    nested_block_comments: false,
    comment_needs_boundary: false,
};

static TOML_SPEC: LangSpec = LangSpec {
    keywords: &["true", "false"],
    line_comment: Some("#"),
    block_comment: None,
    multiline_delims: &["\"\"\"", "'''"],
    escape_in_single: false,
    html_tags: false,
    toml_section: true,
    keywords_case_insensitive: false,

    rust_quirks: false,

    nested_block_comments: false,
    comment_needs_boundary: false,
};

static YAML_SPEC: LangSpec = LangSpec {
    keywords: &["true", "false", "null", "yes", "no", "on", "off", "~"],
    line_comment: Some("#"),
    block_comment: None,
    multiline_delims: &[],
    escape_in_single: false,
    html_tags: false,
    toml_section: false,
    keywords_case_insensitive: true,

    rust_quirks: false,

    nested_block_comments: false,
    comment_needs_boundary: false,
};

static C_SPEC: LangSpec = LangSpec {
    keywords: &[
        "auto",
        "break",
        "case",
        "char",
        "const",
        "continue",
        "default",
        "do",
        "double",
        "else",
        "enum",
        "extern",
        "float",
        "for",
        "goto",
        "if",
        "inline",
        "int",
        "long",
        "register",
        "return",
        "short",
        "signed",
        "sizeof",
        "static",
        "struct",
        "switch",
        "typedef",
        "union",
        "unsigned",
        "void",
        "volatile",
        "while",
        "bool",
        "class",
        "namespace",
        "public",
        "private",
        "protected",
        "virtual",
        "template",
        "typename",
        "this",
        "new",
        "delete",
        "try",
        "catch",
        "throw",
        "constexpr",
        "noexcept",
        "override",
        "final",
        "explicit",
        "friend",
        "operator",
        "mutable",
        "using",
        "nullptr",
        "true",
        "false",
    ],
    line_comment: Some("//"),
    block_comment: Some(("/*", "*/")),
    multiline_delims: &[],
    escape_in_single: true,
    html_tags: false,
    toml_section: false,
    keywords_case_insensitive: false,

    rust_quirks: false,

    nested_block_comments: false,
    comment_needs_boundary: false,
};

static JAVA_SPEC: LangSpec = LangSpec {
    keywords: &[
        "abstract",
        "assert",
        "boolean",
        "break",
        "byte",
        "case",
        "catch",
        "char",
        "class",
        "const",
        "continue",
        "default",
        "do",
        "double",
        "else",
        "enum",
        "extends",
        "final",
        "finally",
        "float",
        "for",
        "goto",
        "if",
        "implements",
        "import",
        "instanceof",
        "int",
        "interface",
        "long",
        "native",
        "new",
        "package",
        "private",
        "protected",
        "public",
        "return",
        "short",
        "static",
        "strictfp",
        "super",
        "switch",
        "synchronized",
        "this",
        "throw",
        "throws",
        "transient",
        "try",
        "void",
        "volatile",
        "while",
        "var",
        "record",
        "sealed",
        "permits",
        "true",
        "false",
        "null",
    ],
    line_comment: Some("//"),
    block_comment: Some(("/*", "*/")),
    multiline_delims: &[],
    escape_in_single: true,
    html_tags: false,
    toml_section: false,
    keywords_case_insensitive: false,

    rust_quirks: false,

    nested_block_comments: false,
    comment_needs_boundary: false,
};

static HTML_SPEC: LangSpec = LangSpec {
    keywords: &[],
    line_comment: None,
    block_comment: Some(("<!--", "-->")),
    multiline_delims: &[],
    escape_in_single: false,
    html_tags: true,
    toml_section: false,
    keywords_case_insensitive: false,

    rust_quirks: false,

    nested_block_comments: false,
    comment_needs_boundary: false,
};

static CSS_SPEC: LangSpec = LangSpec {
    keywords: &[
        "color",
        "background",
        "background-color",
        "margin",
        "margin-top",
        "margin-right",
        "margin-bottom",
        "margin-left",
        "padding",
        "padding-top",
        "padding-right",
        "padding-bottom",
        "padding-left",
        "display",
        "position",
        "top",
        "right",
        "bottom",
        "left",
        "width",
        "height",
        "font",
        "font-size",
        "font-weight",
        "font-family",
        "border",
        "border-color",
        "border-width",
        "border-style",
        "text-align",
        "text-decoration",
        "flex",
        "grid",
        "gap",
        "align-items",
        "justify-content",
        "overflow",
        "visibility",
        "opacity",
        "z-index",
        "cursor",
        "content",
        "@media",
        "@import",
        "@font-face",
        "@keyframes",
        "@charset",
        "@page",
        "@supports",
    ],
    line_comment: None,
    block_comment: Some(("/*", "*/")),
    multiline_delims: &[],
    escape_in_single: true,
    html_tags: false,
    toml_section: false,
    keywords_case_insensitive: true,

    rust_quirks: false,

    nested_block_comments: false,
    comment_needs_boundary: false,
};

/// Scanner state carried across lines.
enum State {
    Normal,
    BlockComment,
    MultiString { delim: &'static str },
}

struct Scanner<'a> {
    spec: &'a LangSpec,
    state: State,
    /// Nesting depth while in a nested block comment (Rust).
    block_depth: usize,
}

impl<'a> Scanner<'a> {
    fn new(spec: &'a LangSpec) -> Self {
        Self {
            spec,
            state: State::Normal,
            block_depth: 0,
        }
    }

    /// Scan one line into `(class, text)` spans, updating cross-line state.
    fn scan_line(&mut self, chars: &[char]) -> Vec<(TokenClass, String)> {
        let mut spans: Vec<(TokenClass, String)> = Vec::new();
        let mut i = 0usize;
        while i < chars.len() {
            match self.state {
                State::BlockComment => {
                    let (start, end) = self.spec.block_comment.unwrap_or(("/*", "*/"));
                    let next_open = find_str(chars, i, start);
                    let next_close = find_str(chars, i, end);
                    let nested_open = self.spec.nested_block_comments
                        && next_open.is_some_and(|pos| next_close.is_none_or(|close| pos < close));
                    if nested_open {
                        let pos = next_open.unwrap();
                        push_span(
                            &mut spans,
                            TokenClass::Comment,
                            &chars[i..pos + start.len()],
                        );
                        i = pos + start.len();
                        self.block_depth += 1;
                    } else if let Some(pos) = next_close {
                        push_span(&mut spans, TokenClass::Comment, &chars[i..pos + end.len()]);
                        i = pos + end.len();
                        self.block_depth = self.block_depth.saturating_sub(1);
                        if self.block_depth == 0 {
                            self.state = State::Normal;
                        }
                    } else {
                        push_span(&mut spans, TokenClass::Comment, &chars[i..]);
                        i = chars.len();
                    }
                }
                State::MultiString { delim } => {
                    if let Some(pos) = find_str(chars, i, delim) {
                        push_span(&mut spans, TokenClass::String, &chars[i..pos + delim.len()]);
                        i = pos + delim.len();
                        self.state = State::Normal;
                    } else {
                        push_span(&mut spans, TokenClass::String, &chars[i..]);
                        i = chars.len();
                    }
                }
                State::Normal => {
                    i = self.scan_normal(&mut spans, chars, i);
                }
            }
        }
        spans
    }

    /// Scan one token in `Normal` state; returns the next index.
    fn scan_normal(
        &mut self,
        spans: &mut Vec<(TokenClass, String)>,
        chars: &[char],
        i: usize,
    ) -> usize {
        // Line comment: the rest of the line is a comment.
        if let Some(marker) = self.spec.line_comment
            && starts_with(chars, i, marker)
        {
            if self.spec.comment_needs_boundary
                && i > 0
                && !matches!(chars[i - 1], c if c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | '<' | '>'))
            {
                // Mid-word `#` in shell (e.g. `foo#bar`) is not a comment.
                push_span(spans, TokenClass::Plain, &chars[i..=i]);
                return i + 1;
            }
            push_span(spans, TokenClass::Comment, &chars[i..]);
            return chars.len();
        }
        // Block comment open.
        if let Some((start, _end)) = self.spec.block_comment
            && starts_with(chars, i, start)
        {
            push_span(spans, TokenClass::Comment, &chars[i..i + start.len()]);
            self.state = State::BlockComment;
            self.block_depth = 1;
            return i + start.len();
        }
        // HTML tag name: `<name` or `</name` is a keyword.
        if self.spec.html_tags
            && chars[i] == '<'
            && chars
                .get(i + 1)
                .is_some_and(|c| c.is_ascii_alphabetic() || *c == '/')
        {
            let mut j = i + 1;
            if chars.get(j) == Some(&'/') {
                j += 1;
            }
            let name_start = j;
            while j < chars.len()
                && (chars[j].is_ascii_alphanumeric() || chars[j] == '-' || chars[j] == ':')
            {
                j += 1;
            }
            if j > name_start {
                push_span(spans, TokenClass::Keyword, &chars[i..j]);
                return j;
            }
            push_span(spans, TokenClass::Plain, &chars[i..=i]);
            return i + 1;
        }
        // TOML `[section]` header at line start.
        if self.spec.toml_section && i == 0 && chars[i] == '[' {
            let end = chars
                .iter()
                .position(|c| *c == ']')
                .map_or(chars.len(), |p| p + 1);
            push_span(spans, TokenClass::Keyword, &chars[i..end]);
            return end;
        }
        // Multi-line string delimiter.
        for delim in self.spec.multiline_delims {
            if starts_with(chars, i, delim) {
                push_span(spans, TokenClass::String, &chars[i..i + delim.len()]);
                self.state = State::MultiString { delim };
                return i + delim.len();
            }
        }
        // Rust raw string: r#*"..."#* (before the identifier branch).
        if self.spec.rust_quirks
            && let Some(end) = raw_string_end(chars, i)
        {
            push_span(spans, TokenClass::String, &chars[i..end]);
            return end;
        }
        // At-rule / decorator: `@name` is a keyword when the language lists it.
        if chars[i] == '@' && chars.get(i + 1).is_some_and(|&c| c.is_ascii_alphabetic()) {
            let mut j = i + 1;
            while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '-') {
                j += 1;
            }
            let word: String = chars[i..j].iter().collect();
            let class = if self.is_keyword(&word) {
                TokenClass::Keyword
            } else {
                TokenClass::Plain
            };
            push_span(spans, class, &chars[i..j]);
            return j;
        }
        // YAML null marker `~`.
        if chars[i] == '~' && self.spec.keywords.contains(&"~") {
            push_span(spans, TokenClass::Keyword, &chars[i..=i]);
            return i + 1;
        }
        // Rust char literal: 'x' or '\n'.
        if chars[i] == '\''
            && self.spec.rust_quirks
            && let Some(end) = char_literal_end(chars, i)
        {
            push_span(spans, TokenClass::String, &chars[i..end]);
            return end;
        }
        // Rust lifetime: `'a`, `'static` — plain, never a string.
        if chars[i] == '\''
            && self.spec.rust_quirks
            && chars
                .get(i + 1)
                .is_some_and(|c| c.is_ascii_alphabetic() || *c == '_')
        {
            let mut j = i + 1;
            while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            push_span(spans, TokenClass::Plain, &chars[i..j]);
            return j;
        }
        // Quoted string on this line.
        if chars[i] == '"' || chars[i] == '\'' {
            let escape = chars[i] == '"' || self.spec.escape_in_single;
            let end = scan_quoted(chars, i, chars[i], escape);
            push_span(spans, TokenClass::String, &chars[i..end]);
            return end;
        }
        // Number.
        if chars[i].is_ascii_digit() {
            let mut j = i;
            while j < chars.len()
                && (chars[j].is_ascii_alphanumeric()
                    || chars[j] == '_'
                    || (chars[j] == '.' && chars.get(j + 1).is_some_and(|&c| c.is_ascii_digit())))
            {
                j += 1;
            }
            push_span(spans, TokenClass::Number, &chars[i..j]);
            return j;
        }
        // Identifier / keyword / type.
        if chars[i].is_ascii_alphabetic() || chars[i] == '_' || chars[i] == '$' {
            let mut j = i;
            while j < chars.len()
                && (chars[j].is_ascii_alphanumeric() || chars[j] == '_' || chars[j] == '$')
            {
                j += 1;
            }
            let word: String = chars[i..j].iter().collect();
            let class = if self.is_keyword(&word) || chars[i].is_ascii_uppercase() {
                TokenClass::Keyword
            } else {
                TokenClass::Plain
            };
            push_span(spans, class, &chars[i..j]);
            return j;
        }
        // Everything else: whitespace, punctuation.
        push_span(spans, TokenClass::Plain, &chars[i..=i]);
        i + 1
    }

    fn is_keyword(&self, word: &str) -> bool {
        if self.spec.keywords_case_insensitive {
            self.spec
                .keywords
                .iter()
                .any(|k| k.eq_ignore_ascii_case(word))
        } else {
            self.spec.keywords.contains(&word)
        }
    }
}

/// Append `text` to `spans`, merging into the previous span when the
/// class matches.
fn push_span(spans: &mut Vec<(TokenClass, String)>, class: TokenClass, text: &[char]) {
    if text.is_empty() {
        return;
    }
    let piece: String = text.iter().collect();
    if let Some((prev_class, prev)) = spans.last_mut()
        && *prev_class == class
    {
        prev.push_str(&piece);
    } else {
        spans.push((class, piece));
    }
}

/// Whether `chars[i..]` starts with `pat`.
fn starts_with(chars: &[char], i: usize, pat: &str) -> bool {
    let pat_chars = pat.chars().collect::<Vec<_>>();
    i + pat_chars.len() <= chars.len() && chars[i..i + pat_chars.len()] == pat_chars[..]
}

/// First index at or after `from` where `pat` occurs in `chars`.
fn find_str(chars: &[char], from: usize, pat: &str) -> Option<usize> {
    let pat_chars = pat.chars().collect::<Vec<_>>();
    if pat_chars.is_empty() || from + pat_chars.len() > chars.len() {
        return None;
    }
    (from..=chars.len() - pat_chars.len())
        .find(|&pos| chars[pos..pos + pat_chars.len()] == pat_chars[..])
}

/// Scan a quoted string starting at `i`; returns the end index (exclusive).
/// An unclosed string consumes to end of line.
fn scan_quoted(chars: &[char], i: usize, quote: char, escape: bool) -> usize {
    let mut j = i + 1;
    while j < chars.len() {
        if escape && chars[j] == '\\' {
            j = (j + 2).min(chars.len());
            continue;
        }
        if chars[j] == quote {
            return j + 1;
        }
        j += 1;
    }
    chars.len()
}

/// End index (exclusive) of a Rust raw string `r#*"..."#*` starting at `i`.
fn raw_string_end(chars: &[char], i: usize) -> Option<usize> {
    if chars.get(i) != Some(&'r') {
        return None;
    }
    let mut j = i + 1;
    let mut hashes = 0usize;
    while chars.get(j) == Some(&'#') {
        hashes += 1;
        j += 1;
    }
    if chars.get(j) != Some(&'"') {
        return None;
    }
    let mut k = j + 1;
    while k < chars.len() {
        if chars[k] == '"' {
            let mut h = 0usize;
            while chars.get(k + 1 + h) == Some(&'#') {
                h += 1;
            }
            if h == hashes {
                return Some(k + 1 + hashes);
            }
        }
        k += 1;
    }
    Some(chars.len())
}

/// End index (exclusive) of a Rust char literal `'x'` or `'\n'` starting at `i`.
fn char_literal_end(chars: &[char], i: usize) -> Option<usize> {
    if chars.get(i) != Some(&'\'') {
        return None;
    }
    // Escaped form: '\n' (4 chars).
    if chars.get(i + 1) == Some(&'\\') && chars.get(i + 3) == Some(&'\'') {
        return Some(i + 4);
    }
    // Plain form: 'x' (3 chars), content is not itself a quote.
    if chars.get(i + 1).is_some_and(|c| *c != '\'') && chars.get(i + 2) == Some(&'\'') {
        return Some(i + 3);
    }
    None
}
