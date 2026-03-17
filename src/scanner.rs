use crate::types::TargetSnippet;
use anyhow::{Context, Result};
use std::{collections::HashSet, fs, path::Path};
use tree_sitter::{Language, Node, Parser};
use walkdir::WalkDir;

pub struct Scanner;

impl Scanner {
    pub fn scan_root(root: &Path) -> Result<Vec<TargetSnippet>> {
        let mut parser = Parser::new();
        let mut snippets = Vec::new();

        for entry in WalkDir::new(root)
            .into_iter()
            .filter_entry(|e| e.file_name() != "node_modules" && e.file_name() != ".git")
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_file())
        {
            let path = entry.path();
            if !is_supported(path) {
                continue;
            }

            let source = fs::read_to_string(path)
                .with_context(|| format!("failed to read file {}", path.display()))?;
            let language = language_for_path(path);
            parser
                .set_language(&language)
                .context("failed to configure parser language")?;
            let Some(tree) = parser.parse(&source, None) else {
                continue;
            };
            collect_from_tree(path, &source, tree.root_node(), &mut snippets);
        }

        Ok(dedupe(snippets))
    }
}

fn collect_from_tree(path: &Path, source: &str, root: Node<'_>, snippets: &mut Vec<TargetSnippet>) {
    let mut stack = vec![root];

    while let Some(node) = stack.pop() {
        let kind = node.kind();
        if is_function_kind(kind) {
            let text = node.utf8_text(source.as_bytes()).unwrap_or_default();
            let is_async = has_async_modifier(node, source);
            if is_async && (text.contains("setTimeout(") || text.contains("sleep(")) {
                snippets.push(snippet(path, node, source));
            }
            if text.contains("TODO") || text.contains("FIXME") {
                snippets.push(snippet(path, node, source));
            }
        }

        if kind == "catch_clause" {
            let text = node.utf8_text(source.as_bytes()).unwrap_or_default();
            let body = text
                .split_once('{')
                .and_then(|(_, after)| after.rsplit_once('}').map(|(inner, _)| inner.trim()))
                .unwrap_or("");
            let body_trim = body.trim();
            let body_without_semicolon = body_trim.trim_end_matches(';').trim();
            let console_log_only = body_without_semicolon.starts_with("console.log(")
                && body_without_semicolon.ends_with(')')
                && !body_without_semicolon.contains('\n');
            if body_trim.is_empty() || console_log_only {
                snippets.push(snippet(path, node, source));
            }
        }

        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
}

fn dedupe(snippets: Vec<TargetSnippet>) -> Vec<TargetSnippet> {
    let mut out = Vec::new();
    let mut seen: HashSet<(String, usize, usize)> = HashSet::new();
    for s in snippets {
        let key = (s.file_path.display().to_string(), s.line_start, s.line_end);
        if seen.insert(key) {
            out.push(s);
        }
    }
    out
}

fn has_async_modifier(node: Node<'_>, source: &str) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor).any(|child| {
        child.kind() == "async"
            || child
                .utf8_text(source.as_bytes())
                .is_ok_and(|txt| txt == "async")
    })
}

fn is_function_kind(kind: &str) -> bool {
    matches!(
        kind,
        "function_declaration"
            | "function"
            | "function_expression"
            | "arrow_function"
            | "method_definition"
            | "generator_function_declaration"
            | "generator_function"
    )
}

fn snippet(path: &Path, node: Node<'_>, source: &str) -> TargetSnippet {
    let start = node.start_position().row + 1;
    let end = node.end_position().row + 1;
    let source_text = node
        .utf8_text(source.as_bytes())
        .unwrap_or_default()
        .to_string();

    TargetSnippet {
        file_path: path.to_path_buf(),
        line_start: start,
        line_end: end,
        source_text,
    }
}

fn is_supported(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("js" | "jsx" | "ts" | "tsx")
    )
}

fn language_for_path(path: &Path) -> Language {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    match ext {
        "ts" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        "tsx" => tree_sitter_typescript::LANGUAGE_TSX.into(),
        _ => tree_sitter_javascript::LANGUAGE.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::tempdir;

    #[test]
    fn scanner_finds_required_patterns() {
        let dir = tempdir().expect("tempdir");
        let file_path = dir.path().join("sample.ts");
        let mut file = fs::File::create(&file_path).expect("create file");
        writeln!(
            file,
            "async function a() {{ setTimeout(() => {{}}, 100); }}\ntry {{}} catch (e) {{ console.log(e); }}\nfunction b() {{ // TODO fix\n return 1;\n}}"
        )
        .expect("write file");

        let snippets = Scanner::scan_root(dir.path()).expect("scan should work");
        assert!(
            snippets
                .iter()
                .any(|s| s.source_text.contains("setTimeout"))
        );
        assert!(snippets.iter().any(|s| s.source_text.contains("catch")));
        assert!(snippets.iter().any(|s| s.source_text.contains("TODO")));
    }
}
