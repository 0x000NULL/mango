//! Mango's JIT (M6, docs/M6-DESIGN.md): Gekko blocks to Cranelift IR, x86-64 and aarch64,
//! checked block by block against the interpreter under `JIT_CHECK=1`. Not on iOS (the
//! interpreter runs there). Only cranelift-codegen, -frontend and -native: blocks reach their
//! helpers through pointers in a context, so the machine code needs no relocations and lives in
//! our own executable memory (`exec`).

#[cfg(not(target_os = "ios"))]
mod emit;
#[cfg(not(target_os = "ios"))]
pub mod exec;
#[cfg(not(target_os = "ios"))]
mod jit;
#[cfg(not(target_os = "ios"))]
pub use jit::Jit;

/// Whether this build can run the JIT on this target: x86-64 and aarch64, never on iOS.
pub fn supported() -> bool {
    cfg!(all(not(target_os = "ios"), any(target_arch = "x86_64", target_arch = "aarch64")))
}

/// Give `gc` the JIT (`Engine::Jit` runs it; `Engine::Fast` and the interpreter ignore it).
/// Where the platform has none, or it cannot start (no executable memory), the console runs on
/// `run_fast` and the reason comes back.
pub fn install(gc: &mut mango_core::Gamecube) -> Result<(), String> {
    #[cfg(not(target_os = "ios"))]
    if supported() {
        gc.jit = Some(Box::new(Jit::new()?));
        return Ok(());
    }
    let _ = gc;
    Err("no JIT on this platform".into())
}

/// The host's code generator, Cranelift settings fixed for blocks: optimised for speed, no PIC
/// needed (no relocations are ever emitted), frame pointers kept for profilers.
#[cfg(not(target_os = "ios"))]
pub fn host_isa() -> Result<std::sync::Arc<dyn cranelift_codegen::isa::TargetIsa>, String> {
    use cranelift_codegen::settings::{self, Configurable};
    let mut flags = settings::builder();
    flags.set("opt_level", "speed").map_err(|e| e.to_string())?;
    flags.set("preserve_frame_pointers", "true").map_err(|e| e.to_string())?;
    let isa = cranelift_native::builder().map_err(|e| e.to_string())?;
    isa.finish(settings::Flags::new(flags)).map_err(|e| e.to_string())
}

#[cfg(all(test, not(target_os = "ios")))]
mod tests {
    use super::*;
    use cranelift_codegen::control::ControlPlane;
    use cranelift_codegen::ir::{AbiParam, InstBuilder, types};
    use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};

    /// The whole path the block compiler will take: IR built with cranelift-frontend, compiled
    /// for the host, no relocations, copied into our arena, called.
    #[test]
    fn cranelift_code_runs_from_our_arena() {
        let isa = host_isa().unwrap();
        let mut ctx = cranelift_codegen::Context::new();
        ctx.func.signature.call_conv = isa.default_call_conv();
        ctx.func.signature.params.push(AbiParam::new(types::I32));
        ctx.func.signature.returns.push(AbiParam::new(types::I32));
        let mut fctx = FunctionBuilderContext::new();
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fctx);
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        b.seal_block(entry);
        let x = b.block_params(entry)[0];
        let y = b.ins().imul_imm_s(x, 3);
        let y = b.ins().iadd_imm_s(y, 1);
        b.ins().return_(&[y]);
        b.finalize(isa.frontend_config());
        let code = ctx.compile(&*isa, &mut ControlPlane::default()).map_err(|e| format!("{:?}", e.inner)).unwrap();
        assert!(code.buffer.relocs().is_empty(), "blocks must need no relocations");
        let bytes = code.code_buffer().to_vec();
        let mut arena = exec::CodeArena::new(64 * 1024).unwrap();
        let f = arena.emit(&bytes).unwrap().unwrap();
        // SAFETY: the code is a complete function of this signature, compiled for this host's
        // default calling convention, which `extern "C"` is.
        let f: extern "C" fn(i32) -> i32 = unsafe { std::mem::transmute(f) };
        assert_eq!(f(14), 43);
    }
}
