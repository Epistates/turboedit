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

use std::sync::OnceLock;
use streaming_iterator::StreamingIterator;
use tree_sitter::{Parser, Query, QueryCursor};
use turboedit_core::Error;
use turboedit_core::Result;

const MAX_SIGNATURE_CHARS: usize = 160;

/// Supported languages for semantic analysis
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Rust,
    Python,
    Javascript,
    Typescript,
    Tsx,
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
            "js" | "mjs" | "cjs" | "jsx" => Some(Self::Javascript),
            "ts" | "mts" | "cts" => Some(Self::Typescript),
            "tsx" => Some(Self::Tsx),
            "go" => Some(Self::Go),
            "cs" => Some(Self::CSharp),
            "c" | "cpp" | "cc" | "cxx" | "h" | "hh" | "hpp" | "hxx" => Some(Self::Cpp),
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
            Self::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
            Self::Go => tree_sitter_go::LANGUAGE.into(),
            Self::CSharp => tree_sitter_c_sharp::LANGUAGE.into(),
            Self::Cpp => tree_sitter_cpp::LANGUAGE.into(),
            Self::Java => tree_sitter_java::LANGUAGE.into(),
        }
    }

    /// Get the default query for identifying major code blocks (functions, classes, etc.)
    pub fn get_query(&self) -> &'static str {
        match self {
            Self::Rust => {
                r#"
                (function_item name: (identifier) @name) @item
                (struct_item name: (type_identifier) @name) @item
                (enum_item name: (type_identifier) @name) @item
                (trait_item name: (type_identifier) @name) @item
                (impl_item type: (type_identifier) @name) @item
                (impl_item type: (generic_type type: (type_identifier) @name)) @item
                (impl_item type: (scoped_type_identifier name: (type_identifier) @name)) @item
                (impl_item type: (generic_type type: (scoped_type_identifier name: (type_identifier) @name))) @item
                (impl_item type: (reference_type type: (type_identifier) @name)) @item
                (impl_item type: (reference_type type: (generic_type type: (type_identifier) @name))) @item
                (impl_item type: (reference_type type: (scoped_type_identifier name: (type_identifier) @name))) @item
                (impl_item type: (reference_type type: (generic_type type: (scoped_type_identifier name: (type_identifier) @name)))) @item
                (mod_item name: (identifier) @name) @item
                (type_item name: (type_identifier) @name) @item
                (const_item name: (identifier) @name) @item
                (static_item name: (identifier) @name) @item
                (macro_definition name: (identifier) @name) @item
                "#
            }
            Self::Python => {
                r#"
                (function_definition name: (identifier) @name) @item
                (class_definition name: (identifier) @name) @item
                "#
            }
            Self::Javascript => {
                r#"
                (function_declaration name: (identifier) @name) @item
                (generator_function_declaration name: (identifier) @name) @item
                (class_declaration name: (identifier) @name) @item
                (method_definition name: (property_identifier) @name) @item
                (variable_declarator name: (identifier) @name value: (arrow_function)) @item
                (variable_declarator name: (identifier) @name value: (function_expression)) @item
                (variable_declarator name: (identifier) @name value: (generator_function)) @item
                "#
            }
            Self::Typescript | Self::Tsx => {
                r#"
                (function_declaration name: (identifier) @name) @item
                (generator_function_declaration name: (identifier) @name) @item
                (class_declaration name: (type_identifier) @name) @item
                (abstract_class_declaration name: (type_identifier) @name) @item
                (method_definition name: (property_identifier) @name) @item
                (variable_declarator name: (identifier) @name value: (arrow_function)) @item
                (variable_declarator name: (identifier) @name value: (function_expression)) @item
                (variable_declarator name: (identifier) @name value: (generator_function)) @item
                (interface_declaration name: (type_identifier) @name) @item
                (type_alias_declaration name: (type_identifier) @name) @item
                (enum_declaration name: (identifier) @name) @item
                "#
            }
            Self::Go => {
                r#"
                (function_declaration name: (identifier) @name) @item
                (method_declaration name: (field_identifier) @name) @item
                (type_spec name: (type_identifier) @name) @item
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
                (enum_declaration name: (identifier) @name) @item
                (namespace_declaration name: (identifier) @name) @item
                (namespace_declaration name: (qualified_name) @name) @item
                "#
            }
            Self::Cpp => {
                r#"
                (function_definition declarator: (function_declarator declarator: (identifier) @name)) @item
                (function_definition declarator: (function_declarator declarator: (field_identifier) @name)) @item
                (function_definition declarator: (function_declarator declarator: (qualified_identifier name: (identifier) @name))) @item
                (function_definition declarator: (pointer_declarator declarator: (function_declarator declarator: (identifier) @name))) @item
                (class_specifier name: (type_identifier) @name) @item
                (struct_specifier name: (type_identifier) @name) @item
                (enum_specifier name: (type_identifier) @name) @item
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
                (annotation_type_declaration name: (identifier) @name) @item
                "#
            }
        }
    }

    fn cached_query(&self) -> Result<&'static Query> {
        let cell = match self {
            Self::Rust => {
                static Q: OnceLock<Query> = OnceLock::new();
                &Q
            }
            Self::Python => {
                static Q: OnceLock<Query> = OnceLock::new();
                &Q
            }
            Self::Javascript => {
                static Q: OnceLock<Query> = OnceLock::new();
                &Q
            }
            Self::Typescript => {
                static Q: OnceLock<Query> = OnceLock::new();
                &Q
            }
            Self::Tsx => {
                static Q: OnceLock<Query> = OnceLock::new();
                &Q
            }
            Self::Go => {
                static Q: OnceLock<Query> = OnceLock::new();
                &Q
            }
            Self::CSharp => {
                static Q: OnceLock<Query> = OnceLock::new();
                &Q
            }
            Self::Cpp => {
                static Q: OnceLock<Query> = OnceLock::new();
                &Q
            }
            Self::Java => {
                static Q: OnceLock<Query> = OnceLock::new();
                &Q
            }
        };

        if let Some(query) = cell.get() {
            return Ok(query);
        }

        let query = Query::new(&self.get_language(), self.get_query())
            .map_err(|e| Error::Other(format!("Failed to create tree-sitter query: {}", e)))?;
        Ok(cell.get_or_init(|| query))
    }
}

fn extract_signature(node_text: &str) -> Option<String> {
    let first_line = node_text.lines().next()?.trim();
    if first_line.is_empty() {
        return None;
    }
    let truncated = match first_line.char_indices().nth(MAX_SIGNATURE_CHARS) {
        Some((idx, _)) => &first_line[..idx],
        None => first_line,
    };
    Some(truncated.to_string())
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

        let query = lang_enum.cached_query()?;

        let mut cursor = QueryCursor::new();
        let mut matches = cursor.matches(query, tree.root_node(), content.as_bytes());

        let mut items = Vec::new();
        while let Some(m) = matches.next() {
            let mut name = String::new();
            let mut kind = "unknown".to_string();
            let mut start_line = 0;
            let mut end_line = 0;
            let mut signature = None;

            for capture in m.captures() {
                let capture_name = query.capture_names()[capture.index as usize];
                if capture_name == "name" {
                    name = content[capture.node.byte_range()].to_string();
                } else if capture_name == "item" {
                    kind = capture.node.kind().to_string();
                    start_line = capture.node.start_position().row + 1; // 1-based
                    end_line = capture.node.end_position().row + 1; // 1-based
                    signature = extract_signature(&content[capture.node.byte_range()]);
                }
            }

            if !name.is_empty() {
                items.push(SemanticItem {
                    name,
                    kind,
                    start_line,
                    end_line,
                    signature,
                });
            }
        }

        // Sort items by start line, then end line for stable output
        items.sort_by_key(|i| (i.start_line, i.end_line));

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
    /// First line of the matched item node, trimmed and truncated to 160 chars
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names_for(extension: &str, source: &str) -> Vec<(String, String)> {
        SemanticEngine::new()
            .analyze(source, extension)
            .unwrap_or_else(|error| panic!("{extension} analysis failed: {error}"))
            .into_iter()
            .map(|item| (item.name, item.kind))
            .collect()
    }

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
            ("jsx", "export function App() { return <div />; }", "App"),
            ("ts", "function hello(): void {}\nclass Thing {}", "hello"),
            (
                "tsx",
                "export const Card = ({ title }: { title: string }) => <div>{title}</div>;",
                "Card",
            ),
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
            ("c", "int add(int a, int b) { return a + b; }", "add"),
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

    #[test]
    fn extension_mapping_covers_new_variants() {
        assert_eq!(Language::from_extension("tsx"), Some(Language::Tsx));
        assert_eq!(Language::from_extension("ts"), Some(Language::Typescript));
        assert_eq!(Language::from_extension("jsx"), Some(Language::Javascript));
        assert_eq!(Language::from_extension("c"), Some(Language::Cpp));
        assert_eq!(Language::from_extension("hh"), Some(Language::Cpp));
        assert_eq!(Language::from_extension("hxx"), Some(Language::Cpp));
    }

    #[test]
    fn rust_extracts_all_major_items_and_impl_variants() {
        let source = r#"
pub mod inner {
    pub const LIMIT: usize = 42;
    pub static NAME: &str = "turbo";
    pub type Alias = Vec<u8>;
}
pub struct Widget<T>(T);
pub enum State { Idle, Running }
pub trait Worker { fn run(&self); }
impl<T> Widget<T> { pub fn new(v: T) -> Self { Self(v) } }
impl inner::Alias {}
impl &State {}
impl<T> Worker for &inner::Widget<T> { fn run(&self) {} }
macro_rules! make_it { () => {}; }
pub fn entry() {}
"#;
        let items = names_for("rs", source);
        for expected in [
            ("inner", "mod_item"),
            ("LIMIT", "const_item"),
            ("NAME", "static_item"),
            ("Alias", "type_item"),
            ("Widget", "struct_item"),
            ("State", "enum_item"),
            ("Worker", "trait_item"),
            ("Widget", "impl_item"),
            ("Alias", "impl_item"),
            ("State", "impl_item"),
            ("new", "function_item"),
            ("make_it", "macro_definition"),
            ("entry", "function_item"),
        ] {
            assert!(
                items.contains(&(expected.0.into(), expected.1.into())),
                "missing {expected:?} in {items:?}"
            );
        }
        // Check that impl_item count is exact (no duplicate captures)
        let impl_count = items.iter().filter(|(_, k)| k == "impl_item").count();
        assert_eq!(impl_count, 4, "unexpected impl_item matches: {items:?}");
    }

    #[test]
    fn python_extracts_functions_and_classes() {
        let source = "class Service:\n    def run(self):\n        pass\ndef helper():\n    pass\n";
        let items = names_for("py", source);
        assert!(items.contains(&("Service".into(), "class_definition".into())));
        assert!(items.contains(&("run".into(), "function_definition".into())));
        assert!(items.contains(&("helper".into(), "function_definition".into())));
    }

    #[test]
    fn javascript_and_jsx_extract_generators_and_expressions() {
        let source = r#"
function plain() {}
function* gen() { yield 1; }
class Box { render() {} }
const arrow = () => 1;
const fnExpr = function named() { return 2; };
const genExpr = function*() { yield 2; };
export const Badge = ({ label }) => <span className="badge">{label}</span>;
"#;
        let items = names_for("jsx", source);
        for expected in [
            ("plain", "function_declaration"),
            ("gen", "generator_function_declaration"),
            ("Box", "class_declaration"),
            ("render", "method_definition"),
            ("arrow", "variable_declarator"),
            ("fnExpr", "variable_declarator"),
            ("genExpr", "variable_declarator"),
            ("Badge", "variable_declarator"),
        ] {
            assert!(
                items.contains(&(expected.0.into(), expected.1.into())),
                "missing {expected:?} in {items:?}"
            );
        }
    }

    #[test]
    fn typescript_and_tsx_extract_types_interfaces_enums_and_abstract_classes() {
        let source = r#"
export interface Props { name: string; }
export type ID = string | number;
export enum Mode { Fast, Safe }
export abstract class Base { abstract run(): void; }
export function* stream() { yield 1; }
export const expr = function() { return 1; };
export function View(props: Props) { return <section>{props.name}</section>; }
"#;
        for ext in ["ts", "tsx"] {
            if ext == "ts" {
                let ts_only = source.replace(
                    "return <section>{props.name}</section>;",
                    "return props.name;",
                );
                let items = names_for(ext, &ts_only);
                for expected in [
                    ("Props", "interface_declaration"),
                    ("ID", "type_alias_declaration"),
                    ("Mode", "enum_declaration"),
                    ("Base", "abstract_class_declaration"),
                    ("stream", "generator_function_declaration"),
                    ("expr", "variable_declarator"),
                    ("View", "function_declaration"),
                ] {
                    assert!(
                        items.contains(&(expected.0.into(), expected.1.into())),
                        "{ext} missing {expected:?} in {items:?}"
                    );
                }
            } else {
                let items = names_for(ext, source);
                for expected in [
                    ("Props", "interface_declaration"),
                    ("ID", "type_alias_declaration"),
                    ("Mode", "enum_declaration"),
                    ("Base", "abstract_class_declaration"),
                    ("stream", "generator_function_declaration"),
                    ("expr", "variable_declarator"),
                    ("View", "function_declaration"),
                ] {
                    assert!(
                        items.contains(&(expected.0.into(), expected.1.into())),
                        "{ext} missing {expected:?} in {items:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn go_extracts_functions_methods_and_type_specs() {
        let source = r#"
package demo
type (
    Alpha struct{}
    Beta interface{}
)
func Top() {}
func (a Alpha) Method() {}
"#;
        let items = names_for("go", source);
        for expected in [
            ("Alpha", "type_spec"),
            ("Beta", "type_spec"),
            ("Top", "function_declaration"),
            ("Method", "method_declaration"),
        ] {
            assert!(
                items.contains(&(expected.0.into(), expected.1.into())),
                "missing {expected:?} in {items:?}"
            );
        }
    }

    #[test]
    fn csharp_extracts_enums_namespaces_records_and_constructors() {
        let source = r#"
namespace Demo.Core {
    public enum Status { Ok, Err }
    public interface IService {}
    public struct Point {}
    public record Item(string Name);
    public class Service {
        public Service() {}
        public void Execute() {}
    }
}
"#;
        let items = names_for("cs", source);
        for expected in [
            ("Demo.Core", "namespace_declaration"),
            ("Status", "enum_declaration"),
            ("IService", "interface_declaration"),
            ("Point", "struct_declaration"),
            ("Item", "record_declaration"),
            ("Service", "class_declaration"),
            ("Service", "constructor_declaration"),
            ("Execute", "method_declaration"),
        ] {
            assert!(
                items.contains(&(expected.0.into(), expected.1.into())),
                "missing {expected:?} in {items:?}"
            );
        }
    }

    #[test]
    fn cpp_and_c_extract_enums_structs_namespaces_and_functions() {
        let cpp_source = r#"
namespace ns {
    enum class Color { Red, Blue };
    struct Vec2 { float x; };
    class Engine {
    public:
        void tick() {}
    };
    void Engine::stop() {}
    char* make_buf() { return nullptr; }
}
"#;
        let items = names_for("cpp", cpp_source);
        for expected in [
            ("ns", "namespace_definition"),
            ("Color", "enum_specifier"),
            ("Vec2", "struct_specifier"),
            ("Engine", "class_specifier"),
            ("tick", "function_definition"),
            ("stop", "function_definition"),
            ("make_buf", "function_definition"),
        ] {
            assert!(
                items.contains(&(expected.0.into(), expected.1.into())),
                "missing {expected:?} in {items:?}"
            );
        }

        let c_items = names_for("c", "enum Kind { A };\nint compute(int x) { return x; }\n");
        assert!(c_items.contains(&("Kind".into(), "enum_specifier".into())));
        assert!(c_items.contains(&("compute".into(), "function_definition".into())));
    }

    #[test]
    fn java_extracts_annotations_enums_records_and_constructors() {
        let source = r#"
public @interface CustomTag {}
public enum Role { ADMIN }
public interface Repo {}
public record Pair(int a, int b) {}
public class App {
    public App() {}
    public void run() {}
}
"#;
        let items = names_for("java", source);
        for expected in [
            ("CustomTag", "annotation_type_declaration"),
            ("Role", "enum_declaration"),
            ("Repo", "interface_declaration"),
            ("Pair", "record_declaration"),
            ("App", "class_declaration"),
            ("App", "constructor_declaration"),
            ("run", "method_declaration"),
        ] {
            assert!(
                items.contains(&(expected.0.into(), expected.1.into())),
                "missing {expected:?} in {items:?}"
            );
        }
    }

    #[test]
    fn signature_is_populated_trimmed_and_utf8_safe() {
        let long_comment = "é".repeat(200);
        let source = format!(
            "  pub fn greet(name: &str) -> String {{\n    name.into()\n}}\npub fn long_fn({long_comment}: ()) {{}}\n"
        );
        let items = SemanticEngine::new().analyze(&source, "rs").unwrap();
        let greet = items.iter().find(|i| i.name == "greet").unwrap();
        assert_eq!(
            greet.signature.as_deref(),
            Some("pub fn greet(name: &str) -> String {")
        );

        let long_fn = items.iter().find(|i| i.name == "long_fn").unwrap();
        let sig = long_fn.signature.as_deref().unwrap();
        assert_eq!(sig.chars().count(), MAX_SIGNATURE_CHARS);
        assert!(sig.starts_with("pub fn long_fn(é"));

        // Verify serde skips None signatures
        let without_sig = SemanticItem {
            name: "x".into(),
            kind: "function_item".into(),
            start_line: 1,
            end_line: 1,
            signature: None,
        };
        let json = serde_json::to_value(&without_sig).unwrap();
        assert!(json.get("signature").is_none());
    }
}
