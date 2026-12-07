//! Reads an APK's package name from its binary AndroidManifest.xml (no aapt needed).

use std::io::Read;
use std::path::Path;

use anyhow::{anyhow, Result};

pub fn package_name(apk: &Path) -> Result<String> {
    let f = std::fs::File::open(apk)?;
    let mut zip = zip::ZipArchive::new(f)?;
    let mut entry = zip.by_name("AndroidManifest.xml")?;
    let mut bytes = Vec::new();
    entry.read_to_end(&mut bytes)?;
    let doc = axmldecoder::parse(&bytes).map_err(|e| anyhow!("manifest: {e:?}"))?;
    let root = doc.get_root().as_ref().ok_or_else(|| anyhow!("empty manifest"))?;
    if let axmldecoder::Node::Element(e) = root {
        if let Some(p) = e.get_attributes().get("package") {
            return Ok(p.clone());
        }
    }
    Err(anyhow!("no package in manifest"))
}
