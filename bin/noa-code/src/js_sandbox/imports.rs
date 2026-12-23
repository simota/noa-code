use std::ops::ControlFlow;

use boa_engine::ast::visitor::{VisitWith, Visitor};

struct ImportFinder {
    found: bool,
}

impl<'ast> Visitor<'ast> for ImportFinder {
    type BreakTy = ();

    fn visit_import_call(
        &mut self,
        _: &'ast boa_engine::ast::expression::ImportCall,
    ) -> ControlFlow<Self::BreakTy> {
        self.found = true;
        ControlFlow::Break(())
    }

    fn visit_import_declaration(
        &mut self,
        _: &'ast boa_engine::ast::declaration::ImportDeclaration,
    ) -> ControlFlow<Self::BreakTy> {
        self.found = true;
        ControlFlow::Break(())
    }
}

pub(super) fn contains_import_in_script(script: &boa_engine::ast::Script) -> bool {
    let mut finder = ImportFinder { found: false };
    let _ = script.visit_with(&mut finder);
    finder.found
}

pub(super) fn contains_import_in_module(module: &boa_engine::ast::Module) -> bool {
    let mut finder = ImportFinder { found: false };
    let _ = module.visit_with(&mut finder);
    finder.found
}
