// Exercise private publication steps without exposing them to library callers.
use crate::fleet_repo_patch_live::suite_oracle::Oracle;
use crate::{export_build_inputs as export, json::Value as V, make_sha256sums as sums};
use std::fs;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};

const FRAGMENT: &str = include_str!("../release_scripts.pyfragment");

#[test]
// make_sha256sums.py: def write_sums(folder)
fn sums_never_chmod_publish_or_unlink_a_replacement() {
    for fail in [false, true] {
        let oracle = Oracle::new(FRAGMENT);
        let folder = oracle.home.join("release");
        fs::create_dir(&folder).unwrap();
        let sentinel = oracle.home.join("sentinel");
        fs::File::create(&sentinel).unwrap();
        fs::set_permissions(&sentinel, fs::Permissions::from_mode(0o600)).unwrap();
        let result = sums::write_sums_with(&folder, |_, _| {
            let path = fs::read_dir(&folder)?.next().unwrap()?.path();
            fs::remove_file(&path)?;
            symlink(&sentinel, &path)?;
            if fail {
                return Err(std::io::Error::other("interrupted"));
            }
            Ok(())
        });
        assert_eq!(sentinel.metadata().unwrap().mode() & 0o777, 0o600);
        assert!(result.is_err());
        assert!(!folder.join(sums::SUM_NAME).is_symlink());
        let entry = fs::read_dir(&folder).unwrap().next().unwrap().unwrap();
        assert_eq!(fs::read_link(entry.path()).unwrap(), sentinel);
    }
}

#[test]
// export-build-inputs.py: def main()
fn export_final_rename_refuses_empty_destination() {
    let mut oracle = Oracle::new(FRAGMENT);
    let staging = oracle.home.join("staging");
    let dest = oracle.home.join("output");
    fs::create_dir(&staging).unwrap();
    fs::create_dir(&dest).unwrap();
    let ino = dest.metadata().unwrap().ino();
    let expected = oracle.ask(&V::Array(vec![
        V::string("publish"),
        V::string(dest.to_str().unwrap()),
    ]));
    let error = export::publish_bundle(
        &fs::File::open(&oracle.home).unwrap(),
        staging.file_name().unwrap(),
        &dest,
    )
    .unwrap_err();
    let actual = V::Array(vec![
        V::integer(1),
        V::string(""),
        V::string(format!("{error}\n")),
    ]);
    assert_eq!(actual, expected);
    assert_eq!(dest.metadata().unwrap().ino(), ino);
    assert!(staging.is_dir());
}
