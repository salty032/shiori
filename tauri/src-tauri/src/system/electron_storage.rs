use rusty_leveldb::{Options, DB};
use std::{fs, path::Path};

const KEYS: [&str; 6] = [
    "shiori-view-mode",
    "shiori-sidebar-width",
    "shiori-detail-width",
    "shiori.searchHistory",
    "shiori-setup-guide-v1",
    "shiori-product-tour-offered-v1",
];

fn decode(bytes: &[u8]) -> Option<String> {
    let (&encoding, data) = bytes.split_first()?;
    if data.len() > 128 * 1024 {
        return None;
    }
    match encoding {
        1 => Some(data.iter().copied().map(char::from).collect()),
        0 if data.len() % 2 == 0 => {
            let units: Vec<_> = data
                .chunks_exact(2)
                .map(|p| u16::from_le_bytes([p[0], p[1]]))
                .collect();
            String::from_utf16(&units).ok()
        }
        _ => None,
    }
}

// LevelDB may write logs or compact on open. Only open a disposable local copy.
pub fn read(data_dir: &Path) -> Result<Vec<(String, String)>, String> {
    let src = data_dir.join("Local Storage").join("leveldb");
    let io_err = |_: std::io::Error| "Cannot copy Electron preferences".to_owned();
    if !src.join("CURRENT").try_exists().map_err(io_err)? {
        return Ok(Vec::new());
    }
    let tmp = tempfile::tempdir().map_err(io_err)?;
    for entry in fs::read_dir(&src).map_err(io_err)? {
        let entry = entry.map_err(io_err)?;
        let name = entry.file_name();
        let file = name.to_string_lossy();
        if entry.file_type().map_err(io_err)?.is_file()
            && (file == "CURRENT"
                || file.starts_with("MANIFEST-")
                || file.ends_with(".log")
                || file.ends_with(".ldb")
                || file.ends_with(".sst"))
        {
            fs::copy(entry.path(), tmp.path().join(&name)).map_err(io_err)?;
        }
    }
    let options = Options {
        create_if_missing: false,
        paranoid_checks: true,
        ..Options::default()
    };
    let mut db = DB::open(tmp.path(), options).map_err(|_| "Cannot open Electron preferences")?;
    let snapshot = db.get_snapshot();
    let mut result = Vec::new();
    for key in KEYS {
        let raw = format!("_file://\0\x01{key}");
        let value = db
            .get_at(&snapshot, raw.as_bytes())
            .map_err(|_| "Cannot read Electron preferences")?;
        if let Some(text) = value.as_deref().and_then(decode) {
            result.push((key.to_owned(), text));
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_shiori_file_origin_and_preserves_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("Local Storage").join("leveldb");
        fs::create_dir_all(&dir).unwrap();
        {
            let mut db = DB::open(&dir, Options::default()).unwrap();
            db.put(b"_file://\0\x01shiori-view-mode", b"\x01timeline")
                .unwrap();
            db.put(b"_file://\0\x01unrelated", b"\x01foo").unwrap();
            db.put(b"_https://example.com\0\x01shiori-detail-width", b"\x01300")
                .unwrap();
            let mut value = vec![0];
            value.extend("[\"テスト\"]".encode_utf16().flat_map(u16::to_le_bytes));
            db.put(b"_file://\0\x01shiori.searchHistory", &value)
                .unwrap();
            db.flush().unwrap();
        }
        let original = fs::read(dir.join("CURRENT")).unwrap();
        let expected = vec![
            ("shiori-view-mode".to_string(), "timeline".to_string()),
            (
                "shiori.searchHistory".to_string(),
                "[\"テスト\"]".to_string(),
            ),
        ];
        assert_eq!(read(tmp.path()).unwrap(), expected);
        assert_eq!(fs::read(dir.join("CURRENT")).unwrap(), original);
        if let Some(profile) = std::env::var_os("SHIORI_TEST_ELECTRON_FIXTURE") {
            assert_eq!(read(Path::new(&profile)).unwrap(), expected);
        }
    }
}
