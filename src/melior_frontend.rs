use crate::llvm_ir::{
    TranspileError, transpile_mlir_llvm_dialect, transpile_mlir_llvm_dialect_lossy,
    transpile_mlir_llvm_dialect_pure_ski,
};
use melior::{
    Context,
    dialect::DialectRegistry,
    ir::Module,
    ir::operation::{OperationLike, WalkOrder, WalkResult},
    utility::register_all_dialects,
};

pub fn transpile_mlir_with_melior(
    source: &str,
    lossy: bool,
    pure_ski: bool,
) -> Result<String, TranspileError> {
    let registry = DialectRegistry::new();
    register_all_dialects(&registry);

    let context = Context::new();
    context.append_dialect_registry(&registry);
    context.load_all_available_dialects();

    let Some(module) = Module::parse(&context, source) else {
        return Err(TranspileError::new(
            "melior could not parse this as MLIR; raw .ll needs conversion to MLIR LLVM dialect first",
        ));
    };

    let mut saw_llvm_dialect = false;
    module
        .as_operation()
        .walk(WalkOrder::PreOrder, |operation| {
            if operation
                .name()
                .as_string_ref()
                .as_str()
                .is_ok_and(|name| name.starts_with("llvm."))
            {
                saw_llvm_dialect = true;
            }
            WalkResult::Advance
        });

    if !saw_llvm_dialect {
        return Err(TranspileError::new(
            "melior parsed the module, but no llvm.* dialect operations were found",
        ));
    }

    let text = module.as_operation().to_string();
    if pure_ski {
        transpile_mlir_llvm_dialect_pure_ski(&text)
    } else if lossy {
        transpile_mlir_llvm_dialect_lossy(&text)
    } else {
        transpile_mlir_llvm_dialect(&text)
    }
}
