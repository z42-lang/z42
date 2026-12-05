//! Process entry for the z42vm command-line host.

mod command;
mod startup;

/// Reads the original OS argument vector and returns the process exit code.
/// No Rust values or allocations cross the launcher boundary.
#[no_mangle]
extern "C" fn z42_main_v1() -> i32 {
    match std::panic::catch_unwind(|| command::run_from(std::env::args_os())) {
        Ok(Ok(())) => 0,
        Ok(Err(error)) => {
            eprintln!("Error: {error:?}");
            1
        }
        Err(_) => {
            eprintln!("z42vm: runtime panicked");
            1
        }
    }
}
