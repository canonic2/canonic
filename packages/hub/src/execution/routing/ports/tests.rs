//! Real bind proof, durable contention and exact-marker release.

use super::*;
use crate::features::configuration::Configuration;

#[test]
fn leases_coordinate_profiles_and_preserve_replacements() {
    let temp = assert_fs::TempDir::new().unwrap();
    let directory = temp.path().join("leases");
    let recipe=Configuration::parse("version: 2\nservices:\n  acme:\n    kind: process\n    command: [/bin/sleep, '5']\n    ports: {PORT: {protocol: tcp}}\n",None,&BTreeMap::new()).unwrap().recipe;
    let select = |root: &str| {
        Selection::at(
            &directory,
            &recipe,
            root,
            "workspace",
            "gen",
            &BTreeSet::new(),
        )
        .unwrap()
    };
    let first = select("one");
    let one = first.leases.clone();
    assert!(TcpListener::bind((Ipv4Addr::LOCALHOST, one["PORT"].port)).is_err());
    first.claim().unwrap();
    let second = select("two");
    let two = second.leases.clone();
    assert_ne!(one["PORT"].port, two["PORT"].port);
    second.claim().unwrap();
    assert_eq!(release(&two), Vec::<String>::new());
    assert_eq!(release(&two), Vec::<String>::new());
    let mut replacement = one["PORT"].clone();
    replacement.token = id().unwrap();
    storage::atomic(&path(&replacement), &storage::encode(&replacement).unwrap()).unwrap();
    assert_eq!(release(&one), ["port_lease_mismatch"]);
    assert!(path(&replacement).exists());
    assert_eq!(
        release(&BTreeMap::from([("PORT".into(), replacement)])),
        Vec::<String>::new()
    );
}

#[test]
fn fixed_ports_refuse_foreign_binds_and_retained_leases() {
    let temp = assert_fs::TempDir::new().unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let recipe=Configuration::parse(&format!("version: 2\nservices:\n  acme:\n    kind: process\n    command: [/bin/sleep, '5']\n    ports: {{DYNAMIC_PORT: {{protocol: tcp}}, PORT: {{protocol: tcp, fixed: {port}}}}}\n"),None,&BTreeMap::new()).unwrap().recipe;
    let select = || {
        Selection::at(
            &temp.path().join("leases"),
            &recipe,
            "one",
            "workspace",
            "gen",
            &BTreeSet::new(),
        )
    };
    assert_eq!(select().err().unwrap().code, "port_unavailable");
    drop(listener);
    let first = select().unwrap();
    let leases = first.leases.clone();
    assert_ne!(leases["DYNAMIC_PORT"].port, port);
    first.claim().unwrap();
    assert_eq!(select().err().unwrap().code, "port_leased");
    assert_eq!(release(&leases), Vec::<String>::new());
}

#[test]
fn allocation_bounds_and_unknown_host_storage_refuse_without_adoption() {
    let temp = assert_fs::TempDir::new().unwrap();
    let recipe=Configuration::parse("version: 2\nservices:\n  acme:\n    kind: process\n    command: [/bin/sleep, '5']\n    ports: {PORT: {protocol: tcp}}\n",None,&BTreeMap::new()).unwrap().recipe;
    let directory = temp.path().join("leases");
    let select = |avoid: &BTreeSet<u16>| {
        Selection::at(&directory, &recipe, "one", "workspace", "gen", avoid)
    };
    assert_eq!(
        select(&(1..=u16::MAX).collect()).err().unwrap().code,
        "port_capacity"
    );
    let (_, held) = locked(&directory).unwrap();
    assert_eq!(
        select(&BTreeSet::new()).err().unwrap().code,
        "port_lease_busy"
    );
    drop(held);
    let selected = select(&BTreeSet::new()).unwrap();
    let leases = selected.leases.clone();
    let marker = path(&leases["PORT"]);
    storage::atomic(&marker, b"foreign marker").unwrap();
    assert_eq!(selected.claim().unwrap_err().code, "port_lease_mismatch");
    assert_eq!(fs::read(&marker).unwrap(), b"foreign marker");
    assert_eq!(release(&leases), ["corrupt_state"]);
    fs::remove_file(marker).unwrap();
    fs::rename(&directory, temp.path().join("retained")).unwrap();
    storage::directory(&directory).unwrap();
    assert_eq!(release(&leases), ["path_replaced"]);
    assert!(temp.path().join("retained/allocator.lock").exists());
}
