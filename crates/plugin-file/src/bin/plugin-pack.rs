//! Makes a plugin file from a folder: `plugin-pack <folder> <file>.csplugin`.

use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [folder, file] = args.as_slice() else {
        eprintln!("usage: plugin-pack <folder> <file>.csplugin");
        return ExitCode::FAILURE;
    };
    match plugin_file::pack(Path::new(folder), Path::new(file)) {
        Ok(packed) => {
            println!("{file}: {} files, {} bytes", packed.files, packed.bytes);
            ExitCode::SUCCESS
        }
        Err(why) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}
