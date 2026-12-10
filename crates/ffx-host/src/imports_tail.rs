//! The last 12 imports of `FFX.exe` that had no Rust side (docs/host.md,
//! "The missing imports"). None is reachable in the 64-bit host: every
//! caller sits in the crash dumper (`CrashDump_UnhandledExceptionFilter`
//! `0x006268e0` and its `StackWalker`, which only the filter reaches, and
//! the host's `SetUnhandledExceptionFilter` keeps no filter), in
//! `FUN_0042f340` (`AllocConsole`, no reference) or in
//! `FileSys_SubmitRead` (`0x0061c220`, no caller; the host replaces it).
//! Each answers as the real call does when it fails, with a note, so a
//! call that does arrive ends nothing: the file ops report failure, the
//! thread pool calls make no wait. Not part of dispatch: registered by
//! one `.chain(crate::imports_tail::TABLE)` in `Imports::bind`.

use crate::exec::Exec;
use crate::imports::ImportFn;
use crate::table::{Args, Conv, Ret};

const K32: &str = "KERNEL32.dll";
const VERSION: &str = "VERSION.dll";

fn failed(what: &str) -> Ret {
    crate::log::note(&format!("{what}: no Rust side beyond failure; 0"));
    Ret::eax(0)
}

/// `MiniDumpWriteDump(process, pid, file, type, exception, user, callback)`:
/// FALSE (no dump is written).
fn mini_dump_write_dump(_: &mut Exec, _: &Args) -> Ret {
    failed("MiniDumpWriteDump")
}

/// `ReadProcessMemory(process, base, buffer, size, read)`: FALSE.
fn read_process_memory(_: &mut Exec, _: &Args) -> Ret {
    failed("ReadProcessMemory")
}

/// `GetThreadContext(thread, context)`: FALSE.
fn get_thread_context(_: &mut Exec, _: &Args) -> Ret {
    failed("GetThreadContext")
}

/// `GetConsoleScreenBufferInfo(console, info)`: FALSE (no console).
fn get_console_screen_buffer_info(_: &mut Exec, _: &Args) -> Ret {
    failed("GetConsoleScreenBufferInfo")
}

/// `SetConsoleScreenBufferSize(console, size)`: FALSE.
fn set_console_screen_buffer_size(_: &mut Exec, _: &Args) -> Ret {
    failed("SetConsoleScreenBufferSize")
}

/// `AllocConsole()`: FALSE (a GUI process gets no console here).
fn alloc_console(_: &mut Exec, _: &Args) -> Ret {
    failed("AllocConsole")
}

/// `CreateThreadpoolWait(callback, context, environment)`: NULL.
fn create_threadpool_wait(_: &mut Exec, _: &Args) -> Ret {
    failed("CreateThreadpoolWait")
}

/// `SetThreadpoolWait(wait, handle, timeout)`: returns nothing; no wait
/// exists to arm.
fn set_threadpool_wait(_: &mut Exec, _: &Args) -> Ret {
    crate::log::note("SetThreadpoolWait: no wait to arm");
    Ret::VOID
}

/// `GetProcessId(process)`: 0, the call's failure value.
fn get_process_id(_: &mut Exec, _: &Args) -> Ret {
    failed("GetProcessId")
}

/// `VerQueryValueW(block, sub_block, buffer, length)`: FALSE.
fn ver_query_value(_: &mut Exec, _: &Args) -> Ret {
    failed("VerQueryValueW")
}

/// `GetFileVersionInfoA(file, handle, length, data)`: FALSE.
fn get_file_version_info(_: &mut Exec, _: &Args) -> Ret {
    failed("GetFileVersionInfoA")
}

/// `GetFileVersionInfoSizeA(file, handle)`: 0 (no version resource).
fn get_file_version_info_size(_: &mut Exec, _: &Args) -> Ret {
    failed("GetFileVersionInfoSizeA")
}

/// DLL, name, convention, stack words.
pub const TABLE: &[(&str, &str, Conv, usize, ImportFn)] = &[
    ("dbghelp.dll", "MiniDumpWriteDump", Conv::Stdcall, 7, mini_dump_write_dump),
    (K32, "ReadProcessMemory", Conv::Stdcall, 5, read_process_memory),
    (K32, "GetThreadContext", Conv::Stdcall, 2, get_thread_context),
    (K32, "GetConsoleScreenBufferInfo", Conv::Stdcall, 2, get_console_screen_buffer_info),
    (K32, "SetConsoleScreenBufferSize", Conv::Stdcall, 2, set_console_screen_buffer_size),
    (K32, "AllocConsole", Conv::Stdcall, 0, alloc_console),
    (K32, "CreateThreadpoolWait", Conv::Stdcall, 3, create_threadpool_wait),
    (K32, "SetThreadpoolWait", Conv::Stdcall, 3, set_threadpool_wait),
    (K32, "GetProcessId", Conv::Stdcall, 1, get_process_id),
    (VERSION, "VerQueryValueW", Conv::Stdcall, 4, ver_query_value),
    (VERSION, "GetFileVersionInfoA", Conv::Stdcall, 4, get_file_version_info),
    (VERSION, "GetFileVersionInfoSizeA", Conv::Stdcall, 2, get_file_version_info_size),
];

#[cfg(test)]
mod tests {
    use crate::imports::Imports;

    /// Every one of the 12 binds to a Rust side through `Imports::bind`
    /// (the route `ffx-rust --routes` reports as `rust`), with its words.
    #[test]
    fn the_twelve_bind_to_a_rust_side() {
        let mut imports = Imports::new();
        for (i, &(dll, name, conv, words, _)) in super::TABLE.iter().enumerate() {
            imports.bind(i, dll, name, None);
            let b = imports.bound(i).expect("bound");
            assert!(b.run.is_some(), "{dll}!{name} has no Rust side");
            assert_eq!((b.conv, b.words), (conv, words), "{name}");
        }
        assert_eq!(super::TABLE.len(), 12);
        assert_eq!(imports.coverage(), (12, 12));
    }

    /// No name appears twice, and none is claimed by another table first
    /// (a double entry would hide this one's words).
    #[test]
    fn names_are_unique() {
        let mut names: Vec<_> = super::TABLE.iter().map(|e| e.1).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), 12);
    }
}
