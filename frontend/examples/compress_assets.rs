//! Writes `.br` and `.gz` siblings for a built web bundle's compressible files,
//! which the backend serves to browsers that accept them (docs/web.md). Fails when
//! the WASM module is over its size budget.
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::Instant,
};

/// Largest WASM module accepted, plain and as brotli. Raise these only for code
/// that is worth every visitor's download (docs/client-performance.md).
const WASM_BUDGET: [usize; 2] = [8_900_000, 2_100_000];
const EXTENSIONS: [&str; 7] = ["wasm", "js", "css", "ttf", "svg", "json", "webmanifest"];

fn files(directory: &Path, found: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path.is_dir() {
            files(&path, found)?;
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| EXTENSIONS.contains(&e))
        {
            found.push(path);
        }
    }
    Ok(())
}

fn brotli(bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut out = vec![];
    let params = brotli::enc::BrotliEncoderParams {
        quality: 11,
        lgwin: 24,
        size_hint: bytes.len(),
        ..Default::default()
    };
    brotli::BrotliCompress(&mut &*bytes, &mut out, &params)?;
    Ok(out)
}

fn gzip(bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut encoder = flate2::write::GzEncoder::new(vec![], flate2::Compression::best());
    encoder.write_all(bytes)?;
    encoder.finish()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut found = vec![];
    for directory in std::env::args_os().skip(1) {
        files(Path::new(&directory), &mut found)?;
    }
    if found.is_empty() {
        return Err("usage: compress_assets BUNDLE_DIRECTORY...".into());
    }
    let started = Instant::now();
    // One thread per file: the WASM module dominates and compresses alone.
    std::thread::scope(|scope| {
        let tasks: Vec<_> = found
            .iter()
            .map(|path| {
                scope.spawn(move || -> std::io::Result<String> {
                    let bytes = fs::read(path)?;
                    let (br, gz) = (brotli(&bytes)?, gzip(&bytes)?);
                    if path.extension().is_some_and(|e| e == "wasm")
                        && (bytes.len() > WASM_BUDGET[0] || br.len() > WASM_BUDGET[1])
                    {
                        return Err(std::io::Error::other(format!(
                            "{} is {} bytes, {} as brotli; the budget is {WASM_BUDGET:?}",
                            path.display(),
                            bytes.len(),
                            br.len()
                        )));
                    }
                    let mut line = format!("{}: {}", path.display(), bytes.len());
                    for (extension, packed) in [("br", br), ("gz", gz)] {
                        let mut name = path.clone().into_os_string();
                        name.push(".");
                        name.push(extension);
                        line.push_str(&format!(", {extension} {}", packed.len()));
                        // A sibling that saves nothing would only cost a decode.
                        if packed.len() < bytes.len() {
                            fs::write(name, packed)?;
                        }
                    }
                    Ok(line)
                })
            })
            .collect();
        for task in tasks {
            println!("{}", task.join().map_err(|_| "Compression failed")??);
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    })?;
    println!("Compressed in {:.1} s", started.elapsed().as_secs_f64());
    Ok(())
}
