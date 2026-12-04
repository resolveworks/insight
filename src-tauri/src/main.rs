// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(all(not(debug_assertions)), windows_subsystem = "windows")]

fn main() {
    let context = tauri::generate_context!();

    #[cfg(target_os = "macos")]
    let library = "../Frameworks/libonnxruntime.dylib";
    #[cfg(target_os = "linux")]
    let library = "onnxruntime/libonnxruntime.so";
    #[cfg(target_os = "windows")]
    let library = "onnxruntime.dll";

    // Only the staged build has a bundled runtime. Unbundled development runs
    // can use Xberg's normal discovery, including an explicit ORT_DYLIB_PATH.
    if let Ok(resources) =
        tauri::utils::platform::resource_dir(context.package_info(), &tauri::Env::default())
    {
        let runtime = resources.join(library);
        if runtime.is_file() {
            // SAFETY: we're at process startup, before starting Tauri or its
            // async runtime. Xberg loads this library only if OCR needs it.
            unsafe { std::env::set_var("ORT_DYLIB_PATH", runtime) };
        }
    }

    insight_lib::run(context);
}
