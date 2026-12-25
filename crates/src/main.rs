#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]

mod cli;

fn main() {
    if cli::is_cli_invocation() {
        #[cfg(windows)]
        attach_console();
        if let Some(command) = cli::parse() {
            risuko_cli::run_to_exit(cli::run(command));
        }
    }

    #[cfg(not(target_os = "android"))]
    risuko_desktop::run();
}

// The release build has no console of its own, so a terminal would see nothing
#[cfg(windows)]
fn attach_console() {
    const PARENT_PROCESS: u32 = u32::MAX;
    #[link(name = "kernel32")]
    extern "system" {
        fn AttachConsole(process_id: u32) -> i32;
    }
    // SAFETY: takes a plain number and changes nothing but the console of this process
    unsafe {
        AttachConsole(PARENT_PROCESS);
    }
}
