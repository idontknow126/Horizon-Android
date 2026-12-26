// Wave-4 PR-A fixture: regions built with `RegionWriter` (inline, external
// .mcc, sparse, empty, cleared chunks) are read back chunk-by-chunk with
// identical `ChunkRecord` bytes, and the file bytes are identical through
// `RegionFile::export` after a reopen-and-compare pass.
use horizon_core::position::ChunkPos;
use horizon_world::{
    compression::Compression,
    nbt::{JavaString, Limits, NamedTag, Tag},
    region::{ChunkRecord, RegionFile, RegionWriter},
};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT: AtomicU64 = AtomicU64::new(0);

/// The external-`.mcc` threshold: a payload of this many bytes takes 256
/// sectors, which `RegionWriter` stores in a `c.X.Z.mcc` file.
const EXTERNAL_LEN: usize = 255 * 4096 - 4;

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "horizon-pread-parity-{}-{stamp}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(path.join("region")).unwrap();
        fs::create_dir_all(path.join("export")).unwrap();
        Self(path)
    }
    fn region(&self) -> PathBuf {
        self.0.join("region/r.0.0.mca")
    }
    fn external(&self) -> PathBuf {
        self.0.join("region/c.1.0.mcc")
    }
    /// A fresh folder for the next export: exports publish by hard link
    /// (they never overwrite) and write external `.mcc` siblings.
    fn fresh_export(&self) -> PathBuf {
        let _ = fs::remove_dir_all(self.0.join("export"));
        fs::create_dir_all(self.0.join("export")).unwrap();
        self.0.join("export/r.0.0.mca")
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn tag(name: &str) -> NamedTag {
    NamedTag {
        name: JavaString::from(""),
        tag: Tag::compound([("protector", Tag::String(name.into()))]),
    }
}

fn record(name: &str) -> ChunkRecord {
    ChunkRecord::from_nbt(&tag(name), Compression::Zlib, 1234, Limits::default()).unwrap()
}

/// A record too large for inline storage: `Compression::None` over a payload
/// past the 256-sector threshold. Its bytes are compared raw (`nbt` would
/// not parse them).
fn external_record() -> ChunkRecord {
    ChunkRecord {
        compression: Compression::None,
        compressed: vec![7; EXTERNAL_LEN],
        timestamp: 1234,
    }
}

/// The chunk the fixture expects at each position, compared as the raw
/// compressed bytes of the record it must read back as (`None` where the
/// chunk reads back as absent: "cleared" was deleted; the "empty" chunk has
/// no sections but still saves its marker).
fn expect(region: &RegionFile, chunk: ChunkPos, want: Option<ChunkRecord>) {
    let got = region.read(chunk).unwrap();
    assert_eq!(
        got.as_ref().map(|r| (&r.compressed, r.timestamp)),
        want.as_ref().map(|r| (&r.compressed, r.timestamp)),
        "chunk {chunk:?} differs"
    );
}

/// `export` must reproduce a `RegionWriter`-written file exactly (it
/// preserves untouched compressed bytes and timestamps; after an in-place
/// write the sector layout may differ, so there the export only has to be
/// deterministic and read back the same records).
fn assert_export_matches_file(directory: &Directory) {
    let before = fs::read(directory.region()).unwrap();
    let exported = directory.fresh_export();
    RegionFile::open(directory.region())
        .unwrap()
        .export(&exported, &[])
        .unwrap();
    let export = fs::read(&exported).unwrap();
    let _ = fs::remove_file(&exported);
    assert_eq!(before, export, "the export differs from the file");
}

/// Two exports of the same file are byte-identical, and the exported region
/// reads back the same records as the file itself.
fn assert_export_is_faithful(directory: &Directory) {
    let first = directory.fresh_export();
    RegionFile::open(directory.region())
        .unwrap()
        .export(&first, &[])
        .unwrap();
    let second = directory.fresh_export();
    RegionFile::open(directory.region())
        .unwrap()
        .export(&second, &[])
        .unwrap();
    assert_eq!(
        fs::read(&first).unwrap(),
        fs::read(&second).unwrap(),
        "the export is not deterministic"
    );
    let source = RegionFile::open(directory.region()).unwrap();
    let exported = RegionFile::open(&first).unwrap();
    let _ = fs::remove_file(&first);
    let _ = fs::remove_file(&second);
    for (pos, _) in source.chunks() {
        assert_eq!(
            source
                .read(pos)
                .unwrap()
                .map(|r| (r.compressed, r.timestamp)),
            exported
                .read(pos)
                .unwrap()
                .map(|r| (r.compressed, r.timestamp)),
            "exported chunk {pos:?} differs"
        );
    }
}

#[test]
fn regions_round_trip_byte_identically_through_reads_and_export() {
    let dir = Directory::new();
    let mut writer = RegionWriter::create(dir.region()).unwrap();
    writer
        .write(ChunkPos::new(0, 0), &record("inline"))
        .unwrap();
    writer
        .write(ChunkPos::new(1, 0), &external_record())
        .unwrap();
    writer
        .write(ChunkPos::new(3, 2), &record("sparse"))
        .unwrap();
    writer.finish().unwrap();

    assert_export_matches_file(&dir);
    let region = RegionFile::open(dir.region()).unwrap();
    expect(&region, ChunkPos::new(0, 0), Some(record("inline")));
    expect(&region, ChunkPos::new(1, 0), Some(external_record()));
    expect(&region, ChunkPos::new(3, 2), Some(record("sparse")));
    // A never-written chunk of this region, and one of another region.
    assert!(region.read(ChunkPos::new(15, 15)).unwrap().is_none());
    assert!(region.read(ChunkPos::new(32, 0)).is_err());
    drop(region);

    // One full write-clear-reopen cycle through the in-place write path: the
    // "empty" chunk is written (it has no sections), the "sparse" one cleared;
    // the chunks that stayed read back with their original bytes and the
    // export stays faithful to the file's records.
    let mut region = RegionFile::open_writable(dir.region(), false).unwrap();
    region.write(ChunkPos::new(2, 2), &record("empty")).unwrap();
    region.clear(ChunkPos::new(3, 2), 4321).unwrap();
    drop(region);

    assert_export_is_faithful(&dir);
    let region = RegionFile::open(dir.region()).unwrap();
    expect(&region, ChunkPos::new(0, 0), Some(record("inline")));
    expect(&region, ChunkPos::new(1, 0), Some(external_record()));
    expect(&region, ChunkPos::new(2, 2), Some(record("empty")));
    expect(&region, ChunkPos::new(3, 2), None);
    assert!(region.read(ChunkPos::new(5, 5)).unwrap().is_none());
    assert_eq!(
        region.read(ChunkPos::new(0, 0)).unwrap().unwrap().timestamp,
        1234
    );
}

/// The `.mcc` data of an external chunk is byte-identical after a reopen and
/// an export, and the exported region reads it back identically.
#[test]
fn external_chunk_data_survives_a_reopen_and_export() {
    let dir = Directory::new();
    let mut writer = RegionWriter::create(dir.region()).unwrap();
    writer
        .write(ChunkPos::new(1, 0), &external_record())
        .unwrap();
    writer.finish().unwrap();
    let before = fs::read(dir.external()).unwrap();

    let exported = dir.fresh_export();
    RegionFile::open(dir.region())
        .unwrap()
        .export(&exported, &[])
        .unwrap();
    // The export carries the external reference; the .mcc bytes are untouched.
    assert_eq!(before, fs::read(dir.external()).unwrap());
    let region = RegionFile::open(&exported).unwrap();
    let read = region.read(ChunkPos::new(1, 0)).unwrap().unwrap();
    assert_eq!(read.compression, Compression::None);
    assert_eq!(read.compressed, before);
    assert_eq!(read.timestamp, 1234);
    let _ = fs::remove_file(&exported);
}
