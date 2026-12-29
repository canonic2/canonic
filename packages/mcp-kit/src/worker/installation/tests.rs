use super::*;

const STORE: &str = ".acme-mcp";
const EXECUTABLE: &str = "acme";

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let mut id = [0; 16];
        getrandom::fill(&mut id).unwrap();
        let folder = std::env::temp_dir().join(format!("mcp-install-{}", crate::content::hex(&id)));
        Self(canonic_supervisor_kit::endpoint::prepare_directory(folder).unwrap())
    }

    fn image(&self, build: &str) -> Image {
        let anchor = self.0.join(EXECUTABLE);
        let digest = crate::content::hex(&Sha256::digest(build.as_bytes()));
        let folder = self.0.join(STORE).join(&digest);
        let folder = canonic_supervisor_kit::endpoint::prepare_directory(folder).unwrap();
        let image = folder.join(EXECUTABLE);
        fs::write(&image, build).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&image, fs::Permissions::from_mode(0o500)).unwrap();
        }
        private_options()
            .create_new(true)
            .open(folder.join("use.lock"))
            .unwrap();
        Image {
            format: 1,
            anchor,
            image,
            digest,
            build: build.into(),
            resident: "test-resident".into(),
            wire: wire::VERSION,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn selection_reuses_the_cached_image_and_preserves_an_executing_lease() {
    let fixture = Fixture::new();
    let store = fixture.0.join(STORE);
    let source = fixture.0.join("selected");
    let pin = || {
        cache_selected(
            &store,
            File::open(&source).unwrap(),
            EXECUTABLE,
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap()
    };
    fs::write(&source, "original").unwrap();
    let first = pin();
    let reused = pin();
    let worker = hold_image_at(&reused.path).unwrap();
    assert_eq!(first.path, reused.path);
    fs::write(&source, "new release").unwrap();
    let replacement = pin();
    assert_ne!(first.digest, replacement.digest);
    assert_eq!(fs::read_to_string(&first.path).unwrap(), "original");
    drop(first.lease);
    drop(reused.lease);
    let _ = pin();
    assert!(first.path.is_file());
    drop(worker);
    let _ = pin();
    assert!(!first.path.exists());
}

#[test]
fn selecting_an_executable_waits_for_another_cache_publisher() {
    let fixture = Fixture::new();
    let store = canonic_supervisor_kit::endpoint::prepare_directory(fixture.0.join(STORE)).unwrap();
    let source = fixture.0.join("selected");
    fs::write(&source, "release").unwrap();
    let publisher = private_options()
        .create(true)
        .open(store.join("publication.lock"))
        .unwrap();
    publisher.try_lock().unwrap();
    let pin = |duration| {
        cache_selected(
            &store,
            File::open(&source).unwrap(),
            EXECUTABLE,
            Instant::now() + duration,
        )
    };
    assert_eq!(
        pin(Duration::from_millis(30)).err().unwrap().kind(),
        io::ErrorKind::TimedOut,
    );
    std::thread::scope(|scope| {
        scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            drop(publisher);
        });
        let cached = pin(Duration::from_secs(5)).unwrap();
        assert_eq!(fs::read_to_string(cached.path).unwrap(), "release");
    });
}

#[test]
fn publishing_requires_the_running_executable_and_writes_a_verified_receipt() {
    let fixture = Fixture::new();
    let anchor = fixture.0.join(EXECUTABLE);
    let running = fixture.0.join("running");
    fs::write(&running, "running executable").unwrap();
    fs::write(&anchor, "foreign executable").unwrap();
    let publish = || {
        publish_from(
            &anchor,
            &running,
            STORE,
            EXECUTABLE,
            "1.2.0",
            "acme-contract",
        )
    };
    assert!(publish().is_err());
    assert!(!receipt_path(&anchor).exists());

    fs::copy(&running, &anchor).unwrap();
    let image = publish().unwrap();
    assert_eq!(
        read(&anchor, STORE, EXECUTABLE).unwrap(),
        Some(image.clone())
    );
    assert!(hold_image(&image).is_ok());
    verify(&image, Instant::now() + Duration::from_secs(5)).unwrap();
}

#[test]
fn publication_selects_a_newer_version_and_keeps_a_leased_image() {
    let fixture = Fixture::new();
    canonic_supervisor_kit::endpoint::prepare_directory(fixture.0.join(STORE)).unwrap();
    let old = fixture.image("1.2.0");
    let mut new = fixture.image("1.2.1");
    new.wire = 3;
    let lease = hold_image(&old).unwrap();
    let receipt = receipt_path(&new.anchor);
    let bytes = wire::encode(&new, RECEIPT_BYTES).unwrap();
    StagedFile::write(&receipt, |file| file.write_all(&bytes))
        .unwrap()
        .commit(&receipt)
        .unwrap();

    // Discovery exposes a version mismatch so the caller can request a restart.
    assert!(read(&old.anchor, STORE, EXECUTABLE).is_err());
    let selected = read_newer(&old.anchor, STORE, EXECUTABLE, &old.build).unwrap();
    assert_eq!(selected.as_ref(), Some(&new));
    assert!(
        read_newer(&old.anchor, STORE, EXECUTABLE, &new.build)
            .unwrap()
            .is_none()
    );
    verify(&new, Instant::now() + Duration::from_secs(5)).unwrap();
    let active = new.image.parent().unwrap();
    retire_unused(&fixture.0.join(STORE), active, EXECUTABLE).unwrap();
    assert!(old.image.is_file());
    drop(lease);
    retire_unused(&fixture.0.join(STORE), active, EXECUTABLE).unwrap();
    assert!(!old.image.exists());
    assert!(new.image.is_file());
}
