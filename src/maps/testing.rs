//! Helpers for the tests of the map code.

use std::fs;
use std::path::PathBuf;

/// A scratch `addons/` tree that is removed when dropped.
pub struct Scratch(PathBuf);
impl Scratch {
    pub fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("l4d2d-maps-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("addons/.incoming")).unwrap();
        Self(dir)
    }
    pub fn addons(&self) -> PathBuf {
        self.0.join("addons")
    }
    pub(super) fn incoming(&self) -> PathBuf {
        self.0.join("addons/.incoming")
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::Write;
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in files {
        w.start_file(*name, opts).unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap().into_inner()
}
