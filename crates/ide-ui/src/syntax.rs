//! Fast zero-dependency GPU syntax highlighter producing `egui::text::LayoutJob`s.
//!
//! Guarantees exact byte-for-byte preservation of input text so `egui::TextEdit`
//! cursor offsets and text selections always stay perfectly aligned.

use eframe::egui::text::LayoutJob;
use eframe::egui::{Color32, FontId, TextFormat};

#[derive(Clone, Copy)]
struct SyntaxColors {
    default: Color32,
    keyword: Color32,
    ty: Color32,
    string: Color32,
    number: Color32,
    comment: Color32,
    heading: Color32,
}

const DARK_SYNTAX: SyntaxColors = SyntaxColors {
    default: Color32::from_rgb(228, 228, 231),
    keyword: Color32::from_rgb(197, 134, 192),
    ty: Color32::from_rgb(78, 201, 176),
    string: Color32::from_rgb(206, 145, 120),
    number: Color32::from_rgb(181, 206, 168),
    comment: Color32::from_rgb(106, 153, 85),
    heading: Color32::from_rgb(86, 156, 214),
};

const LIGHT_SYNTAX: SyntaxColors = SyntaxColors {
    default: Color32::from_rgb(24, 24, 27),
    keyword: Color32::from_rgb(147, 51, 234),
    ty: Color32::from_rgb(15, 118, 110),
    string: Color32::from_rgb(180, 83, 9),
    number: Color32::from_rgb(21, 128, 61),
    comment: Color32::from_rgb(113, 113, 122),
    heading: Color32::from_rgb(29, 78, 216),
};

fn fmt(color: Color32) -> TextFormat {
    TextFormat {
        font_id: FontId::monospace(13.0),
        color,
        ..Default::default()
    }
}

/// Highlight `code` according to file extension `ext` (defaults to dark palette).
pub fn highlight_to_layout_job(code: &str, ext: &str) -> LayoutJob {
    highlight_to_layout_job_themed(code, ext, true)
}

/// Highlight `code` according to file extension `ext` and active Dark/Light theme.
pub fn highlight_to_layout_job_themed(code: &str, ext: &str, is_dark: bool) -> LayoutJob {
    let colors = if is_dark { DARK_SYNTAX } else { LIGHT_SYNTAX };
    let mut job = LayoutJob::default();
    let ext = ext.to_ascii_lowercase();

    let slash_comments = matches!(
        ext.as_str(),
        "rs" | "ts" | "tsx" | "js" | "jsx" | "go" | "c" | "cpp" | "h" | "java" | "jsonc"
    );
    let hash_comments = matches!(ext.as_str(), "py" | "toml" | "yml" | "yaml" | "sh" | "ps1");
    let is_markdown = ext == "md";
    let is_toml = ext == "toml";

    for line in code.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if is_markdown && trimmed.starts_with('#') {
            job.append(line, 0.0, fmt(colors.heading));
            continue;
        }
        if is_toml && trimmed.starts_with('[') {
            job.append(line, 0.0, fmt(colors.ty));
            continue;
        }
        highlight_line(&mut job, line, slash_comments, hash_comments, colors);
    }

    job
}

fn highlight_line(
    job: &mut LayoutJob,
    line: &str,
    slash_comments: bool,
    hash_comments: bool,
    colors: SyntaxColors,
) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        let b = bytes[i];

        // Line comments
        if slash_comments && b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            job.append(&line[i..], 0.0, fmt(colors.comment));
            return;
        }
        if hash_comments && b == b'#' {
            job.append(&line[i..], 0.0, fmt(colors.comment));
            return;
        }

        // Double-quoted strings
        if b == b'"' {
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                let ch = bytes[i];
                i += 1;
                if ch == b'"' {
                    break;
                }
            }
            job.append(&line[start..i], 0.0, fmt(colors.string));
            continue;
        }

        // Identifiers / keywords / types
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let ident = &line[start..i];
            let color = if is_keyword(ident) {
                colors.keyword
            } else if is_builtin_type(ident) {
                colors.ty
            } else {
                colors.default
            };
            job.append(ident, 0.0, fmt(color));
            continue;
        }

        // Numeric literals
        if b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.')
            {
                i += 1;
            }
            job.append(&line[start..i], 0.0, fmt(colors.number));
            continue;
        }

        // Plain punctuation / UTF-8 character run
        let start = i;
        let ch_len = line[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
        job.append(&line[start..i], 0.0, fmt(colors.default));
    }
}

fn is_keyword(word: &str) -> bool {
    matches!(
        word,
        "pub"
            | "fn"
            | "let"
            | "mut"
            | "const"
            | "static"
            | "struct"
            | "enum"
            | "trait"
            | "impl"
            | "for"
            | "while"
            | "loop"
            | "match"
            | "if"
            | "else"
            | "return"
            | "async"
            | "await"
            | "use"
            | "mod"
            | "where"
            | "type"
            | "crate"
            | "self"
            | "Self"
            | "true"
            | "false"
            | "function"
            | "export"
            | "import"
            | "from"
            | "interface"
            | "class"
            | "def"
            | "try"
            | "except"
            | "package"
            | "func"
            | "go"
            | "defer"
            | "select"
    )
}

fn is_builtin_type(word: &str) -> bool {
    matches!(
        word,
        "String"
            | "Vec"
            | "Option"
            | "Result"
            | "Some"
            | "None"
            | "Ok"
            | "Err"
            | "Path"
            | "PathBuf"
            | "Arc"
            | "Box"
            | "usize"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "i32"
            | "i64"
            | "f32"
            | "f64"
            | "bool"
            | "char"
            | "str"
            | "number"
            | "boolean"
            | "void"
            | "int"
            | "float"
            | "dict"
            | "list"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_exact_source_text_and_highlights_rust_tokens() {
        let sample = "pub fn main() -> Result<(), String> {\n    let count = 42; // answer\n    println!(\"hi\");\n    Ok(())\n}\n";
        let job = highlight_to_layout_job(sample, "rs");
        assert_eq!(job.text, sample);
        assert!(job.sections.iter().any(|s| s.format.color == DARK_SYNTAX.keyword));
        assert!(job.sections.iter().any(|s| s.format.color == DARK_SYNTAX.ty));
        assert!(job.sections.iter().any(|s| s.format.color == DARK_SYNTAX.number));
        assert!(job.sections.iter().any(|s| s.format.color == DARK_SYNTAX.string));
        assert!(job.sections.iter().any(|s| s.format.color == DARK_SYNTAX.comment));

        let light_job = highlight_to_layout_job_themed(sample, "rs", false);
        assert_eq!(light_job.text, sample);
        assert!(light_job.sections.iter().any(|s| s.format.color == LIGHT_SYNTAX.keyword));
    }

    #[test]
    fn highlights_toml_and_markdown_cleanly() {
        let toml = "[package]\nname = \"godeep\"\n# comment\n";
        let job = highlight_to_layout_job(toml, "toml");
        assert_eq!(job.text, toml);
        assert!(job.sections.iter().any(|s| s.format.color == DARK_SYNTAX.ty));
        assert!(job.sections.iter().any(|s| s.format.color == DARK_SYNTAX.comment));

        let md = "# GoDeep\nHello world\n";
        let md_job = highlight_to_layout_job(md, "md");
        assert_eq!(md_job.text, md);
        assert!(md_job.sections.iter().any(|s| s.format.color == DARK_SYNTAX.heading));
    }
}
