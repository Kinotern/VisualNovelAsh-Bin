use super::*;
use crate::unpack::{EvbFile, PackerKind, UnpackReport};

fn unpacked() -> UnpackedExe {
    UnpackedExe {
        bytes: b"recovered executable".to_vec(),
        evb_files: vec![EvbFile { path: "assets/logo.png".to_owned(), data: vec![1, 2, 3], original_size: 3, compressed: false }],
        report: UnpackReport {
            packer: PackerKind::EnigmaProtector,
            packer_name: String::new(),
            packer_version: String::new(),
            compression: String::new(),
            key_summary: String::new(),
            key_source: String::new(),
            oep: 0,
            packed_ep: 0,
            iat_summary: String::new(),
            sections: vec![],
            extra: vec![],
            input_size: 0,
            output_size: 0,
            output_path: None,
            evb_count: 1,
        },
    }
}

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!("vnab-unpack-output-{}-{}", std::process::id(), SEQUENCE.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn evb_paths_are_relative_and_portable() {
    for invalid in ["", "../x", "/x", "C:\\x", "a//b", "a/./b", "a/CON.txt", "a/x.", "a/x ", "a/x:y"] {
        assert!(relative_path(invalid).is_err(), "{invalid}");
    }
    assert_eq!(relative_path("assets\\名前.png").unwrap(), Path::new("assets").join("名前.png"));
}

#[test]
fn saves_all_embedded_files_without_overwrite() {
    let dir = Temp::new();
    let path = dir.0.join("game.crack.exe");
    let files = publish(&path, &unpacked(), OsStr::new("game.exe"), &Task::silent()).unwrap().unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"recovered executable");
    assert_eq!(fs::read(files.join("game.exe")).unwrap(), b"recovered executable");
    assert_eq!(fs::read(files.join("assets/logo.png")).unwrap(), [1, 2, 3]);
    assert!(publish(&path, &unpacked(), OsStr::new("game.exe"), &Task::silent()).is_err());
    assert_eq!(fs::read(files.join("assets/logo.png")).unwrap(), [1, 2, 3]);
}

#[test]
fn failure_rolls_back_only_new_evb_files() {
    let dir = Temp::new();
    let path = dir.0.join("existing.exe");
    fs::write(&path, b"original").unwrap();
    assert!(publish(&path, &unpacked(), OsStr::new("game.exe"), &Task::silent()).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"original");
    assert!(!dir.0.join("existing.exe.evb").exists());
}

#[test]
fn manifest_conflicts_are_rejected_before_writing() {
    let dir = Temp::new();
    let path = dir.0.join("game.exe");
    let mut data = unpacked();
    data.evb_files.push(EvbFile { path: "Assets".to_owned(), data: vec![], original_size: 0, compressed: false });
    assert!(publish(&path, &data, OsStr::new("game.exe"), &Task::silent()).is_err());
    assert!(fs::read_dir(&dir.0).unwrap().next().is_none());
}

#[test]
fn cancelled_task_never_publishes() {
    let dir = Temp::new();
    let task = Task::silent();
    task.cancel();
    let error = publish(&dir.0.join("game.exe"), &unpacked(), OsStr::new("game.exe"), &task).unwrap_err();
    assert!(crate::task::is_cancelled(&error));
    assert!(fs::read_dir(&dir.0).unwrap().next().is_none());
}

#[test]
fn cancellation_after_first_embedded_file_cleans_partial_output() {
    use std::sync::{Arc, Mutex};
    struct CancelAfterFile(Arc<Mutex<Option<Task>>>);
    impl crate::task::Sink for CancelAfterFile {
        fn progress(&self, done: u64, _: u64) {
            if done == 1 {
                self.0.lock().unwrap().as_ref().unwrap().cancel();
            }
        }
    }
    let dir = Temp::new();
    let slot = Arc::new(Mutex::new(None));
    let task = Task::new(CancelAfterFile(slot.clone()));
    *slot.lock().unwrap() = Some(task.clone());
    let error = publish(&dir.0.join("game.crack.exe"), &unpacked(), OsStr::new("game.exe"), &task).unwrap_err();
    slot.lock().unwrap().take();
    assert!(crate::task::is_cancelled(&error));
    assert!(fs::read_dir(&dir.0).unwrap().next().is_none());
}

#[test]
fn embedded_paths_cannot_shadow_the_bundle_executable() {
    let dir = Temp::new();
    for name in ["GAME.exe", "Game.exe/asset"] {
        let mut data = unpacked();
        data.evb_files[0].path = name.to_owned();
        assert!(publish(&dir.0.join("out.exe"), &data, OsStr::new("game.exe"), &Task::silent()).is_err());
        assert!(fs::read_dir(&dir.0).unwrap().next().is_none());
    }
}
