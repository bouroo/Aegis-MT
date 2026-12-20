//! TypeScript to JavaScript transpilation via swc.
//!
//! The EA runtime accepts `.ts` sources directly. swc parses with the
//! TypeScript syntax and strips type annotations, so no separate type checker
//! runs — type errors are the EA author's problem, not the runtime's.

use swc_core::common::sync::Lrc;
use swc_core::common::{FileName, GLOBALS, Mark, SourceMap};
use swc_core::ecma::ast::Program;
use swc_core::ecma::codegen::Emitter;
use swc_core::ecma::codegen::text_writer::JsWriter;
use swc_core::ecma::parser::Syntax;
use swc_core::ecma::parser::{Parser, StringInput, TsSyntax};
use swc_core::ecma::transforms::base::resolver;
use swc_core::ecma::transforms::typescript::strip;
use thiserror::Error;

/// Failure while transpiling a TypeScript source.
#[derive(Debug, Error)]
pub enum TranspileError {
    #[error("parse error: {0}")]
    Parse(String),
    #[error("codegen error: {0}")]
    Codegen(String),
}

/// Transpiles a TypeScript source into plain JavaScript.
///
/// The output is a script (not a module): EA code is a plain top-level script
/// that defines global callbacks.
pub fn transpile_typescript(source: &str, filename: &str) -> Result<String, TranspileError> {
    let cm: Lrc<SourceMap> = Lrc::default();

    GLOBALS.set(&swc_core::common::Globals::default(), || {
        let fm = Lrc::new(FileName::Custom(filename.to_string()));
        let file = cm.new_source_file(fm, source.to_string());

        let lexer = swc_core::ecma::parser::Lexer::new(
            Syntax::Typescript(TsSyntax::default()),
            swc_core::ecma::ast::EsVersion::default(),
            StringInput::from(&*file),
            None,
        );
        let mut parser = Parser::new_from(lexer);
        let mut program: Program = parser
            .parse_program()
            .map_err(|e| TranspileError::Parse(format!("{e:?}")))?;

        let unresolved_mark = Mark::new();
        let top_level_mark = Mark::new();
        program = program.apply(resolver(unresolved_mark, top_level_mark, true));
        program = program.apply(strip(unresolved_mark, top_level_mark));

        let mut buf = Vec::new();
        {
            let mut emitter = Emitter {
                cfg: swc_core::ecma::codegen::Config::default(),
                cm: cm.clone(),
                comments: None,
                wr: JsWriter::new(cm.clone(), "\n", &mut buf, None),
            };
            emitter
                .emit_program(&program)
                .map_err(|e| TranspileError::Codegen(e.to_string()))?;
        }

        String::from_utf8(buf).map_err(|e| TranspileError::Codegen(format!("non-utf8 output: {e}")))
    })
}

#[cfg(test)]
mod tests {
    use super::{TranspileError, transpile_typescript};

    #[test]
    fn strips_type_annotations() {
        let src = "const x: number = 1;\nfunction f(a: string): number { return a.length; }";
        let out = transpile_typescript(src, "test.ts").unwrap();
        assert!(!out.contains(": number"), "type annotation survived: {out}");
        assert!(!out.contains(": string"), "type annotation survived: {out}");
        assert!(out.contains("const x"));
    }

    #[test]
    fn strips_interfaces() {
        let src = "interface Foo { a: number }\nconst y: Foo = { a: 1 };";
        let out = transpile_typescript(src, "test.ts").unwrap();
        assert!(!out.contains("interface"), "interface survived: {out}");
    }

    #[test]
    fn plain_javascript_passes_through() {
        let src = "const x = 1;";
        let out = transpile_typescript(src, "test.ts").unwrap();
        assert!(out.contains("const x"));
    }

    #[test]
    fn parse_errors_are_reported() {
        let err = transpile_typescript("const = ;", "bad.ts").unwrap_err();
        assert!(matches!(err, TranspileError::Parse(_)), "got {err:?}");
    }
}
