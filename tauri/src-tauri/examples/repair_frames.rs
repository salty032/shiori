//! Offline, single-clip maintenance. Close Shiori first. See usage below.
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use shiori_lib::{
    db::schema::SCHEMA_VERSION,
    video::{ffmpeg::get_frame_signatures, frames::decode_frames, held_frames::spread_held_frames},
};
use std::{
    fs::{self, File},
    io::Write,
    path::Path,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Serialize, Deserialize)]
struct Undo {
    id: i64,
    video: String,
    before: String,
    after: String,
}

fn replace(conn: &mut Connection, record: &Undo, backup: &Path, undo: bool) -> Result<()> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if tx.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))? != SCHEMA_VERSION
        || tx.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))? != "ok"
    {
        return Err("Unsupported or damaged database".into());
    }
    let (old, new) = if undo {
        (&record.after, &record.before)
    } else {
        (&record.before, &record.after)
    };
    if tx.execute(
        "UPDATE video_frames SET data=? WHERE image_id=? AND data=? AND EXISTS
       (SELECT 1 FROM images WHERE id=? AND filepath=? AND media_type='video')",
        params![new, record.id, old, record.id, record.video],
    )? != 1
    {
        return Err("The clip or frame table has changed".into());
    }
    if !undo {
        let mut out = File::create_new(backup)?;
        out.write_all(&serde_json::to_vec(record)?)?;
        out.sync_all()?;
    }
    tx.commit()?;
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let usage="repair_frames preview DB ID FFMPEG | apply DB ID FFMPEG NEW_BACKUP.json | undo DB ID BACKUP.json";
    let (action, db, id, arg, backup) = match args.as_slice() {
        [a, d, i, f] if a == "preview" || a == "undo" => (a, d, i, f, None),
        [a, d, i, f, b] if a == "apply" => (a, d, i, f, Some(b)),
        _ => return Err(usage.into()),
    };
    let id = id.parse::<i64>()?;
    let flags = if action == "preview" {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    };
    let mut conn = Connection::open_with_flags(db, flags)?;
    if action == "undo" {
        let record: Undo = serde_json::from_slice(&fs::read(arg)?)?;
        if id != record.id || decode_frames(&record.before).is_none() {
            return Err("Invalid backup for this clip".into());
        }
        replace(&mut conn, &record, Path::new(arg), true)?;
        println!("Restored clip {id}");
        return Ok(());
    }
    let (video,before):(String,String)=conn.query_row(
        "SELECT filepath,data FROM video_frames JOIN images ON images.id=video_frames.image_id WHERE images.id=? AND media_type='video'",
        [id],|r|Ok((r.get(0)?,r.get(1)?)))?;
    let mut rows = decode_frames(&before).ok_or("No usable frame table")?;
    let decoded = get_frame_signatures(Path::new(arg), Path::new(&video))?;
    let times = decoded.pts.iter().map(|t| t * 1000.0).collect::<Vec<_>>();
    if times.is_empty()
        || times.len() != decoded.signatures.len()
        || rows.iter().any(|r| r.frame_index >= times.len())
    {
        return Err("Incomplete decode or invalid frame index".into());
    }
    let fixed = spread_held_frames(&mut rows, &decoded.signatures, &times);
    println!("Clip {id}: {fixed} duplicate references eligible for repair");
    if fixed == 0 {
        return Ok(());
    }
    // Preserve optional fields, including those absent from legacy rows.
    let mut data: Vec<Vec<serde_json::Value>> = serde_json::from_str(&before)?;
    for (i, (item, row)) in data.iter_mut().zip(rows).enumerate() {
        if item[1] != row.frame_index {
            println!("Row {}: {} -> {}", i + 1, item[1], row.frame_index);
            item[1] = row.frame_index.into();
        }
    }
    if let Some(path) = backup {
        let record = Undo {
            id,
            video,
            before,
            after: serde_json::to_string(&data)?,
        };
        replace(&mut conn, &record, Path::new(path), false)?;
        println!("Updated clip {id}. Undo file: {path}");
    }
    Ok(())
}

#[test]
fn restores_original_table_and_refuses_overwrites() -> Result<()> {
    let mut conn = Connection::open_in_memory()?;
    conn.execute_batch(&format!(
        "PRAGMA user_version={SCHEMA_VERSION};
         CREATE TABLE images(id INTEGER PRIMARY KEY, filepath TEXT, media_type TEXT);
         CREATE TABLE video_frames(image_id INTEGER PRIMARY KEY, data TEXT);
         INSERT INTO images VALUES(1,'clip.mp4','video');
         INSERT INTO video_frames VALUES(1,'[[0,1,1],[0.04,1,1]]');"
    ))?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("undo.json");
    let read = |db: &Connection| {
        db.query_row("SELECT data FROM video_frames", [], |r| {
            r.get::<_, String>(0)
        })
    };
    let record = Undo {
        id: 1,
        video: "clip.mp4".into(),
        before: read(&conn)?,
        after: "[[0,0,1],[0.04,1,1]]".into(),
    };
    replace(&mut conn, &record, &path, false)?;
    assert_eq!(read(&conn)?, record.after);
    let saved: Undo = serde_json::from_slice(&fs::read(&path)?)?;
    replace(&mut conn, &saved, &path, true)?;
    assert_eq!(read(&conn)?, record.before);
    assert!(replace(&mut conn, &saved, &path, true).is_err());
    assert!(replace(&mut conn, &record, &path, false).is_err());
    assert_eq!(read(&conn)?, record.before);
    Ok(())
}
