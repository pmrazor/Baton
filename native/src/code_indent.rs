//! Indentation detection for the code editor.

const MAX_LINES: usize = 2000;
const CANDIDATES: [usize; 4] = [2, 3, 4, 8];

/// Detected or default indentation for a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Indent {
    pub size: usize,
    pub hard_tabs: bool,
}

/// Determines indentation for `text` at `path`, falling back to [`default_for`] when the text
/// has too little or tied evidence.
pub fn detect(text: &str, path: &str) -> Indent {
    detect_from_text(text).unwrap_or_else(|| default_for(path))
}

/// Detects indentation from the first ~2000 lines of `text`, or `None` when there is too little
/// evidence or a tie.
pub fn detect_from_text(text: &str) -> Option<Indent> {
    let mut tab_lines = 0usize;
    let mut space_lines = 0usize;
    let mut counts = [0usize; CANDIDATES.len()];
    let mut prev_spaces: Option<usize> = Some(0);

    for line in text.lines().take(MAX_LINES) {
        let trimmed = line.trim_start_matches([' ', '\t']);
        if trimmed.is_empty() || is_comment_continuation(trimmed) {
            continue;
        }
        if line.starts_with('\t') {
            tab_lines += 1;
            prev_spaces = None;
            continue;
        }
        let spaces = line.bytes().take_while(|&b| b == b' ').count();
        if line.as_bytes().get(spaces) == Some(&b'\t') {
            // Mixed spaces then tab on the same line: do not skew space-step counts.
            prev_spaces = None;
            continue;
        }
        if spaces > 0 {
            space_lines += 1;
            if let Some(prev) = prev_spaces
                && spaces > prev
            {
                let step = spaces - prev;
                if step != 1
                    && let Some(ix) = CANDIDATES.iter().position(|&candidate| candidate == step)
                {
                    counts[ix] += 1;
                }
            }
        }
        prev_spaces = Some(spaces);
    }

    if tab_lines == 0 && space_lines == 0 {
        return None;
    }
    if tab_lines > space_lines {
        return Some(Indent { size: 4, hard_tabs: true });
    }
    if tab_lines == space_lines {
        return None;
    }

    let max = *counts.iter().max().unwrap_or(&0);
    if max == 0 {
        return None;
    }
    let mut best = None;
    for (ix, &count) in counts.iter().enumerate() {
        if count == max {
            if best.is_some() {
                return None;
            }
            best = Some(CANDIDATES[ix]);
        }
    }
    best.map(|size| Indent { size, hard_tabs: false })
}

/// Default indentation chosen from the file's path when the text gives no clear answer.
pub fn default_for(path: &str) -> Indent {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    if matches!(name, "Makefile" | "makefile" | "GNUmakefile" | ".gitmodules") {
        return Indent { size: 4, hard_tabs: true };
    }
    match name.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase()).as_deref() {
        Some("go" | "mk") => Indent { size: 4, hard_tabs: true },
        Some(
            "rs"
            | "py"
            | "pyi"
            | "pyw"
            | "java"
            | "kt"
            | "kts"
            | "c"
            | "h"
            | "cc"
            | "cpp"
            | "cxx"
            | "hh"
            | "hpp"
            | "hxx"
            | "cs"
            | "swift"
            | "php"
            | "phtml",
        ) => Indent { size: 4, hard_tabs: false },
        _ => Indent { size: 2, hard_tabs: false },
    }
}

fn is_comment_continuation(trimmed: &str) -> bool {
    trimmed == "*" || trimmed.starts_with("* ") || trimmed.starts_with("*\t") || trimmed.starts_with("*/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spaces(size: usize) -> Indent {
        Indent { size, hard_tabs: false }
    }

    fn tabs() -> Indent {
        Indent { size: 4, hard_tabs: true }
    }

    #[test]
    fn detects_space_step_sizes_including_three_and_eight() {
        let two = "fn f() {\n  if a {\n    x();\n  }\n}\n";
        assert_eq!(detect(two, "a.rs"), spaces(2));

        let three = "a:\n   b:\n      c: 1\n";
        assert_eq!(detect(three, "a.yaml"), spaces(3));

        let four = "function f() {\n    if (a) {\n        return 1;\n    }\n}\n";
        assert_eq!(detect(four, "a.js"), spaces(4));

        let eight = "void f() {\n        if (a) {\n                g();\n        }\n}\n";
        assert_eq!(detect(eight, "a.c"), spaces(8));
    }

    #[test]
    fn detects_hard_tabs_when_most_indented_lines_start_with_tab() {
        let go = "package main\n\nfunc main() {\n\tif ok {\n\t\tfmt.Println()\n\t}\n}\n";
        assert_eq!(detect(go, "a.rs"), tabs());

        // Tabs outnumber occasional space-indented lines.
        let mostly_tabs = "a\n\tb\n\tc\n    d\n";
        assert_eq!(detect(mostly_tabs, "a.txt"), tabs());

        // Spaces outnumber occasional tab-indented lines.
        let mostly_spaces = "a\n    b\n        c\n\td\n";
        assert_eq!(detect(mostly_spaces, "a.go"), spaces(4));
    }

    #[test]
    fn ignores_step_of_one_and_comment_continuations() {
        // JSDoc block comment lines (` * `, ` */`) are ignored and do not look like 1-space or 3-space indent.
        let doc = concat!(
            "/**\n",
            " * Title\n",
            " *\n",
            " * Body\n",
            " */\n",
            "function f() {\n",
            "  /*\n",
            "   * inner\n",
            "   */\n",
            "  return 1;\n",
            "}\n",
        );
        assert_eq!(detect(doc, "a.rs"), spaces(2));

        // Only 1-space steps -> too little evidence -> default by file type.
        let one_space = "a\n b\n  c\n   d\n";
        assert_eq!(detect_from_text(one_space), None);
        assert_eq!(detect(one_space, "a.rs"), spaces(4));
        assert_eq!(detect(one_space, "a.js"), spaces(2));

        // Pointer dereference `*p = 1;` is NOT a comment continuation.
        let deref = "void f(int *p) {\n    *p = 1;\n}\n";
        assert_eq!(detect(deref, "a.txt"), spaces(4));
    }

    #[test]
    fn ties_and_little_evidence_fall_back_to_file_type_defaults() {
        // Empty and unindented files.
        assert_eq!(detect_from_text(""), None);
        assert_eq!(detect_from_text("fn main() {}\n"), None);

        // Step tie: one +2 and one +4.
        let step_tie = "fn f() {\n  a();\n      b();\n}\n";
        assert_eq!(detect_from_text(step_tie), None);
        assert_eq!(detect(step_tie, "a.rs"), spaces(4));
        assert_eq!(detect(step_tie, "a.ts"), spaces(2));

        // Tab/space line count tie.
        let tab_space_tie = "a\n\tb\n  c\n";
        assert_eq!(detect_from_text(tab_space_tie), None);
        assert_eq!(detect(tab_space_tie, "a.go"), tabs());
        assert_eq!(detect(tab_space_tie, "a.py"), spaces(4));

        // Non-candidate steps only (e.g. +5 alignment).
        let weird = "call(\n     arg);\n";
        assert_eq!(detect_from_text(weird), None);
        assert_eq!(detect(weird, "a.rs"), spaces(4));
    }

    #[test]
    fn file_type_defaults_cover_all_expected_paths() {
        for path in [
            "src/main.rs",
            "app.py",
            "stub.pyi",
            "Main.java",
            "App.kt",
            "build.gradle.kts",
            "foo.c",
            "foo.h",
            "foo.cc",
            "foo.cpp",
            "foo.hpp",
            "Program.cs",
            "App.swift",
            "index.php",
            "UPPER.RS",
        ] {
            assert_eq!(detect("", path), spaces(4), "{path}");
        }

        for path in ["main.go", "Makefile", "dir/Makefile", "rules.mk", "sub/build.MK", ".gitmodules", "a/.gitmodules"] {
            assert_eq!(detect("", path), tabs(), "{path}");
        }

        for path in ["index.ts", "App.tsx", "package.json", "README.md", "style.css", "config.yaml", "notes.txt", "LICENSE"] {
            assert_eq!(detect("", path), spaces(2), "{path}");
        }
    }

    #[test]
    fn inspects_at_most_the_first_two_thousand_lines() {
        let mut text = String::new();
        text.push_str("fn f() {\n  a();\n}\n");
        for _ in 0..MAX_LINES {
            text.push('\n');
        }
        for _ in 0..50 {
            text.push_str("\ttab_line();\n");
        }
        // Tabs appear only after line 2000, so the 2-space indent in the prefix wins.
        assert_eq!(detect(&text, "a.rs"), spaces(2));
    }
}
