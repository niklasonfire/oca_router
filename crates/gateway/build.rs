use std::{
    env, fs,
    io::{self, Write},
    path::Path,
};

fn main() -> io::Result<()> {
    let source = Path::new("../../ui/dist");
    println!("cargo:rerun-if-changed=../../ui/dist");
    let output = env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR");
    let mut generated = fs::File::create(Path::new(&output).join("web_ui.rs"))?;
    if !source.join("index.html").is_file() {
        return writeln!(
            generated,
            "fn asset(_: &str) -> Option<&'static [u8]> {{ None }}"
        );
    }
    let source = source.canonicalize()?;
    println!("cargo:rustc-env=OCAGW_UI_BUNDLED=1");
    writeln!(
        generated,
        "fn asset(path: &str) -> Option<&'static [u8]> {{"
    )?;
    writeln!(generated, "    match path {{")?;
    write_assets(&source, &source, &mut generated)?;
    writeln!(generated, "        _ => None,\n    }}\n}}")
}

fn write_assets(root: &Path, directory: &Path, output: &mut impl Write) -> io::Result<()> {
    let mut entries = fs::read_dir(directory)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            write_assets(root, &path, output)?;
        } else {
            let name = path.strip_prefix(root).expect("entry is under asset root");
            let name = name.to_string_lossy().replace('\\', "/");
            writeln!(
                output,
                "        {name:?} => Some(include_bytes!({path:?})),"
            )?;
        }
    }
    Ok(())
}
