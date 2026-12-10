//! Semantic code analysis using tree-sitter
//!
//! Provides AST-aware search and navigation capabilities for:
//! - Rust
//! - Python
//! - JavaScript/TypeScript
//! - Go
//! - C#
//! - C++
//! - Java

use streaming_iterator::StreamingIterator;
use tree_sitter::{Parser, Query, QueryCursor};
use turboedit_core::Error;
use turboedit_core::Result;

/// Supported languages for semantic analysis
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Rust,
    Python,
    Javascript,
    Typescript,
    Go,
    CSharp,
    Cpp,
    Java,
}

impl Language {
    /// Detect language from file extension
    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext {
            "rs" => Some(Self::Rust),
            "py" => Some(Self::Python),
            "js" | "mjs" | "cjs" => Some(Self::Javascript),
            "ts" | "mts" | "cts" | "tsx" => Some(Self::Typescript),
            "go" => Some(Self::Go),
            "cs" => Some(Self::CSharp),
            "cpp" | "cc" | "cxx" | "h" | "hpp" => Some(Self::Cpp),
            "java" => Some(Self::Java),
            _ => None,
        }
    }

    /// Get the tree-sitter language object
    pub fn get_language(&self) -> tree_sitter::Language {
        match self {
            Self::Rust => tree_sitter_rust::LANGUAGE.into(),
            Self::Python => tree_sitter_python::LANGUAGE.into(),
            Self::Javascript => tree_sitter_javascript::LANGUAGE.into(),
            Self::Typescript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Self::Go => tree_sitter_go::LANGUAGE.into(),
            Self::CSharp => tree_sitter_c_sharp::LANGUAGE.into(),
            Self::Cpp => tree_sitter_cpp::LANGUAGE.into(),
            Self::Java => tree_sitter_java::LANGUAGE.into(),
        }
    }

    /// Get the default query for identifying major code blocks (functions, classes, etc.)
    pub fn get_query(&self) -> &'static str {
        match self {
            Self::Rust => "(function_item name: (identifier) @name) @item",
            Self::Python => {
                r#"
                (function_definition name: (identifier) @name) @item
                (class_definition name: (identifier) @name) @item
            "#
            }
            Self::Javascript => {
                r#"
                (function_declaration name: (identifier) @name) @item
                (class_declaration name: (identifier) @name) @item
                (method_definition name: (property_identifier) @name) @item
                (variable_declarator name: (identifier) @name value: (arrow_function)) @item
            "#
            }
            Self::Typescript => {
                r#"
                (function_declaration name: (identifier) @name) @item
                (class_declaration name: (type_identifier) @name) @item
                (method_definition name: (property_identifier) @name) @item
                (variable_declarator name: (identifier) @name value: (arrow_function)) @item
                "#
            }
            Self::Go => {
                r#"
                (function_declaration name: (identifier) @name) @item
                (type_declaration (type_spec name: (type_identifier) @name)) @item
                (method_declaration name: (field_identifier) @name) @item
            "#
            }
            Self::CSharp => {
                r#"
                (method_declaration name: (identifier) @name) @item
                (constructor_declaration name: (identifier) @name) @item
                (class_declaration name: (identifier) @name) @item
                (interface_declaration name: (identifier) @name) @item
                (struct_declaration name: (identifier) @name) @item
                (record_declaration name: (identifier) @name) @item
                "#
            }
            Self::Cpp => {
                r#"
                (function_definition declarator: (function_declarator declarator: (identifier) @name)) @item
                (function_definition declarator: (function_declarator declarator: (field_identifier) @name)) @item
                (class_specifier name: (type_identifier) @name) @item
                (struct_specifier name: (type_identifier) @name) @item
                (namespace_definition name: (namespace_identifier) @name) @item
                "#
            }
            Self::Java => {
                r#"
                (method_declaration name: (identifier) @name) @item
                (constructor_declaration name: (identifier) @name) @item
                (class_declaration name: (identifier) @name) @item
                (interface_declaration name: (identifier) @name) @item
                (enum_declaration name: (identifier) @name) @item
                (record_declaration name: (identifier) @name) @item
                "#
            }
        }
    }
}

/// Semantic code analysis engine
pub struct SemanticEngine {}

impl Default for SemanticEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl SemanticEngine {
    /// Create a new semantic engine
    pub fn new() -> Self {
        Self {}
    }

    /// Analyze code content to identify semantic items
    pub fn analyze(&self, content: &str, extension: &str) -> Result<Vec<SemanticItem>> {
        let lang_enum = Language::from_extension(extension).ok_or_else(|| {
            Error::Other(format!("Unsupported language extension: {}", extension))
        })?;

        let mut parser = Parser::new();
        parser
            .set_language(&lang_enum.get_language())
            .map_err(|e| Error::Other(format!("Failed to set tree-sitter language: {}", e)))?;

        let tree = parser
            .parse(content, None)
            .ok_or_else(|| Error::Other("Failed to parse content".to_string()))?;

        let query = Query::new(&lang_enum.get_language(), lang_enum.get_query())
            .map_err(|e| Error::Other(format!("Failed to create tree-sitter query: {}", e)))?;

        let mut cursor = QueryCursor::new();
        let mut matches = cursor.matches(&query, tree.root_node(), content.as_bytes());

        let mut items = Vec::new();
        while let Some(m) = matches.next() {
            let mut name = String::new();
            let mut kind = "unknown".to_string();
            let mut start_line = 0;
            let mut end_line = 0;

            for capture in m.captures() {
                let capture_name = query.capture_names()[capture.index as usize];
                if capture_name == "name" {
                    name = content[capture.node.byte_range()].to_string();
                } else if capture_name == "item" {
                    kind = capture.node.kind().to_string();
                    start_line = capture.node.start_position().row + 1; // 1-based
                    end_line = capture.node.end_position().row + 1; // 1-based
                }
            }

            if !name.is_empty() {
                items.push(SemanticItem {
                    name,
                    kind,
                    start_line,
                    end_line,
                });
            }
        }

        // Sort items by start line
        items.sort_by_key(|i| i.start_line);

        Ok(items)
    }
}

/// A semantic item identified in code
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SemanticItem {
    /// Name of the item (e.g., function name, class name)
    pub name: String,
    /// Kind of the item (e.g., function_item, class_definition)
    pub kind: String,
    /// 1-based start line
    pub start_line: usize,
    /// 1-based end line
    pub end_line: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_queries_compile_and_find_symbols() {
        let cases = [
            ("rs", "fn hello() {}\nstruct Thing;", "hello"),
            (
                "py",
                "def hello():\n    pass\nclass Thing:\n    pass",
                "hello",
            ),
            ("js", "function hello() {}\nclass Thing {}", "hello"),
            ("ts", "function hello(): void {}\nclass Thing {}", "hello"),
            (
                "go",
                "package main\nfunc hello() {}\ntype Thing struct {}",
                "hello",
            ),
            ("cs", "class Thing { void Hello() {} }", "Hello"),
            (
                "cpp",
                "namespace demo { class Thing { public: void hello() {} }; }",
                "hello",
            ),
            ("java", "class Thing { void hello() {} }", "hello"),
        ];

        for (extension, source, expected) in cases {
            let items = SemanticEngine::new()
                .analyze(source, extension)
                .unwrap_or_else(|error| panic!("{extension} query failed: {error}"));
            assert!(
                items.iter().any(|item| item.name == expected),
                "{extension} did not find {expected}: {items:?}"
            );
        }
    }
}
