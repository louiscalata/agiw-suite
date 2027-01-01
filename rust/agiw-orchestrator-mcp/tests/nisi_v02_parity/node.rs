use super::{bridge_process, node_binary_from};
use crate::fleet_repo_patch_live::suite_oracle::Oracle;
use agiw_orchestrator_mcp::eci_fast_check::values::{array, s, text};
use agiw_orchestrator_mcp::json::Value;
use agiw_orchestrator_mcp::python_str::fsdecode;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;

// nisi_v02.py: def _node_binary(override)
const ORACLE: &str = r#"
import json, os, sys
from pathlib import Path
from unittest.mock import patch
sys.path.insert(0, sys.argv[1])
import nisi_v02 as mod

root = Path(sys.argv[2]).resolve()
real, fallback = root / "real", root / "fallback"
for file in (real, fallback):
    file.touch(mode=0o755)
    file.chmod(0o755)
(root / "node").symlink_to("real")
(root / "chain").symlink_to("node")
(root / "dangling").symlink_to("missing")
(root / "broken").symlink_to("missing/../real")
(root / "loop").symlink_to("loop")
(root / "directory").symlink_to(".")
(root / "shared" / "sub").mkdir(parents=True, mode=0o700)
(root / "up").symlink_to("shared/sub")
lstat = Path.lstat
for line in sys.stdin:
    case, paths, mode, owner, denied = json.loads(line)
    defaults = tuple(root / path for path in paths)
    real.chmod(mode)
    def metadata(path):
        info = lstat(path)
        if owner and path.name == owner:
            return os.stat_result((info.st_mode, info.st_ino, info.st_dev, info.st_nlink,
                                   os.getuid() + 1, *info[5:]))
        return info
    with patch.object(mod, "_NODE_CANDIDATES", defaults), patch.object(Path, "lstat", metadata), \
         patch.object(os, "access", return_value=False) if denied else patch.object(os, "access", wraps=os.access):
        try:
            result = ["ok", str(mod._node_binary(defaults[0] if case == "explicit" else None))]
        except mod._InvalidEvidence as exc:
            result = [type(exc).__name__.upper(), str(exc)]
    print(json.dumps([list(map(str, defaults)), result]), flush=True)
"#;

#[test]
// nisi_v02.py: def _node_binary(override)
fn node_symlinks_match_python() {
    let mut oracle = Oracle::new(ORACLE);
    for (case, paths, mode, owner, denied) in [
        ("trusted", "node", 0o755, "", false),
        ("chain", "chain", 0o755, "", false),
        ("explicit", "node", 0o755, "", false),
        ("not executable", "node", 0o644, "", false),
        ("other target owner", "node", 0o755, "real", false),
        ("other link owner", "node", 0o755, "node", false),
        ("group writable", "node", 0o775, "", false),
        ("world writable", "node", 0o757, "", false),
        ("directory", "directory", 0o755, "", false),
        ("dangling", "dangling", 0o755, "", false),
        ("cycle", "loop", 0o755, "", false),
        ("denied", "node", 0o755, "", true),
        ("skip denied", "node fallback", 0o755, "", true),
        ("strict resolution", "broken fallback", 0o755, "", false),
        ("intermediate owner", "chain", 0o755, "node", false),
        ("up from a link", "up/../node", 0o755, "shared", false),
    ] {
        let reply = oracle.ask(&Value::Array(vec![
            s(case),
            Value::Array(paths.split_whitespace().map(s).collect()),
            Value::integer(mode),
            s(owner),
            Value::Bool(denied),
        ]));
        let defaults: Vec<_> = array(&array(&reply)[0])
            .iter()
            .map(|p| Path::new(text(p)))
            .collect();
        let candidate = (case == "explicit").then_some(defaults[0]);
        let result = node_binary_from(
            candidate,
            &defaults,
            |path, info| {
                if path.ends_with(owner) && !owner.is_empty() {
                    agiw_posix_sys::getuid() + 1
                } else {
                    info.uid()
                }
            },
            |path| !denied && agiw_posix_sys::access_executable(path),
        );
        let actual = match result {
            Ok(path) => vec![s("ok"), Value::string(fsdecode(path.as_os_str()))],
            Err(error) => vec![s(error.code), s(error.message)],
        };
        assert_eq!(actual, array(&array(&reply)[1]), "{case}");
        if case == "up from a link" {
            assert_eq!(text(&actual[1]), "NODE_UNAVAILABLE", "{case}");
        }
    }
}

#[test]
// nisi_v02.py: def _node_binary(override)
fn node_parent_write_and_group_layouts_match_python() {
    let mut oracle = Oracle::new(
        r#"
import json, os, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import nisi_v02 as mod

root = Path(sys.argv[2]).resolve()
real = root / "lib" / "node"
real.parent.mkdir(mode=0o700)
real.write_bytes(b"node")
real.chmod(0o755)
link = root / "bin" / "node"
link.parent.mkdir(mode=0o700)
link.symlink_to(real)
mod._NODE_CANDIDATES = (link,)
for line in sys.stdin:
    kind = json.loads(line)
    link.parent.chmod(0o700)
    real.parent.chmod(0o700)
    if kind == "bin-world":
        link.parent.chmod(0o707)
    elif kind == "final-world":
        real.parent.chmod(0o707)
    elif kind == "group":
        link.parent.chmod(0o775)
    try:
        result = ["ok", str(mod._node_binary(None))]
    except mod._InvalidEvidence as exc:
        result = [type(exc).__name__.upper(), str(exc)]
    print(json.dumps(result), flush=True)
"#,
    );
    let home = oracle.home.canonicalize().unwrap();
    let real = home.join("lib/node");
    let link = home.join("bin/node");
    for kind in ["bin-world", "final-world", "group"] {
        let expected = oracle.ask(&s(kind));
        fs::set_permissions(link.parent().unwrap(), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(real.parent().unwrap(), fs::Permissions::from_mode(0o700)).unwrap();
        match kind {
            "bin-world" => {
                fs::set_permissions(link.parent().unwrap(), fs::Permissions::from_mode(0o707))
                    .unwrap()
            }
            "final-world" => {
                fs::set_permissions(real.parent().unwrap(), fs::Permissions::from_mode(0o707))
                    .unwrap()
            }
            _ => fs::set_permissions(link.parent().unwrap(), fs::Permissions::from_mode(0o775))
                .unwrap(),
        }
        let result = node_binary_from(
            None,
            &[&link],
            |_, info| info.uid(),
            agiw_posix_sys::access_executable,
        );
        let actual = match result {
            Ok(path) => vec![s("ok"), Value::string(fsdecode(path.as_os_str()))],
            Err(error) => vec![s(error.code), s(error.message)],
        };
        assert_eq!(actual, array(&expected), "{kind}");
    }
}

#[test]
// nisi_v02.py: def _trusted_node(candidate, follow)
fn node_opt_link_holder_directory_matches_python() {
    let mut oracle = Oracle::new(
        r#"
import json, os, sys
from pathlib import Path
from unittest.mock import patch
sys.path.insert(0, sys.argv[1])
import nisi_v02 as mod

root = Path(sys.argv[2]).resolve()
real = root / "cellar" / "node" / "26" / "bin" / "node"
real.parent.mkdir(parents=True, mode=0o700)
real.write_bytes(b"node")
real.chmod(0o755)
holder = root / "opt"
holder.mkdir(mode=0o700)
(holder / "node").symlink_to(Path("..") / "cellar" / "node" / "26")
link = root / "bin" / "node"
link.parent.mkdir(mode=0o700)
link.symlink_to(Path("..") / "opt" / "node" / "bin" / "node")
mod._NODE_CANDIDATES = (link,)
lstat = Path.lstat
for line in sys.stdin:
    kind = json.loads(line)
    holder.chmod(0o700)
    def metadata(path):
        info = lstat(path)
        if kind == "foreign" and path == holder:
            return os.stat_result((info.st_mode, info.st_ino, info.st_dev, info.st_nlink,
                                   os.getuid() + 1, *info[5:]))
        return info
    if kind == "world":
        holder.chmod(0o707)
    with patch.object(Path, "lstat", metadata):
        try:
            result = ["ok", str(mod._node_binary(None))]
        except mod._InvalidEvidence as exc:
            result = [type(exc).__name__.upper(), str(exc)]
    print(json.dumps(result), flush=True)
"#,
    );
    let home = oracle.home.canonicalize().unwrap();
    let holder = home.join("opt");
    let link = home.join("bin/node");
    for kind in ["normal", "world", "foreign"] {
        let expected = oracle.ask(&s(kind));
        fs::set_permissions(&holder, fs::Permissions::from_mode(0o700)).unwrap();
        if kind == "world" {
            fs::set_permissions(&holder, fs::Permissions::from_mode(0o707)).unwrap();
        }
        let result = node_binary_from(
            None,
            &[&link],
            |path, info| {
                if kind == "foreign" && path == holder {
                    agiw_posix_sys::getuid() + 1
                } else {
                    info.uid()
                }
            },
            agiw_posix_sys::access_executable,
        );
        let actual = match result {
            Ok(path) => vec![s("ok"), Value::string(fsdecode(path.as_os_str()))],
            Err(error) => vec![s(error.code), s(error.message)],
        };
        assert_eq!(actual, array(&expected), "{kind}");
        if kind == "normal" {
            assert_eq!(text(&actual[0]), "ok", "{kind}");
        } else {
            assert_eq!(
                actual,
                vec![s("_INVALIDEVIDENCE"), s("NODE_UNAVAILABLE")],
                "{kind}"
            );
        }
    }
}

#[test]
// nisi_v02.py: def _bounded_process(argv, home, timeout, output_limit)
fn node_symlink_without_shebang_matches_python() {
    let mut oracle = Oracle::new(
        r#"
import errno, json, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import nisi_v02 as mod

root = Path(sys.argv[2]).resolve()
target = root / "real"
target.write_bytes(b': > "$0.ran"\n')
target.chmod(0o700)
link = root / "node"
link.symlink_to(target.name)
mod._NODE_CANDIDATES = (link,)
node = mod._node_binary(None)
assert node == target
for line in sys.stdin:
    try:
        mod._bounded_process([str(node), str(root / "bridge"), "status"], root, 5, 2 * 1024 * 1024)
    except OSError as exc:
        assert exc.errno == errno.ENOEXEC
        print(json.dumps([type(exc).__name__.upper(), str(exc)]), flush=True)
    else:
        raise AssertionError("executed text without a shebang")
"#,
    );
    let expected = oracle.ask(&Value::Null);
    let home = oracle.home.canonicalize().unwrap();
    let node = node_binary_from(
        None,
        &[&home.join("node")],
        |_, info| info.uid(),
        agiw_posix_sys::access_executable,
    )
    .expect("trusted default link");
    assert_eq!(node, home.join("real"));
    let error = bridge_process(&node, &home.join("bridge"), &home, 5.0)
        .expect_err("executable text must not run through a shell");
    assert_eq!([s(error.code), s(error.message)], array(&expected));
    assert!(!home.join("real.ran").exists());
}

#[test]
// nisi_v02.py: def probe_nisi_v02_bridge(now, *, home=None, node_binary=None, timeout=2.0)
fn non_utf8_node_path_matches_python() {
    // Where the filesystem permits it, resolve and execute a real byte-named
    // target. On APFS the same name exercises the spawn error instead. Always
    // round-trip raw bytes through a real child's argv as well.
    let mut oracle = Oracle::new(
        r#"
import errno, json, os, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import nisi_v02 as mod

root = Path(sys.argv[2]).resolve()
raw = root / os.fsdecode(b"node-\xff")
regular = root / "regular"
link = root / "node"
regular.write_bytes(b'#!/bin/sh\nprintf "%s\\n" "$0" "$1" "$2"\n')
regular.chmod(0o700)
try:
    raw.hardlink_to(regular)
except OSError as exc:
    if exc.errno != errno.EILSEQ:
        raise
else:
    link.symlink_to(raw.name)
    mod._NODE_CANDIDATES = (link,)
    raw = mod._node_binary(None)

def run(node, bridge):
    try:
        code, data = mod._bounded_process([str(node), str(bridge), "status"], root, 5, 2 * 1024 * 1024)
        return [code, list(data)]
    except OSError as exc:
        return [type(exc).__name__.upper(), str(exc)]

for line in sys.stdin:
    print(json.dumps([str(raw), run(raw, regular), run(regular, raw)]), flush=True)
"#,
    );
    let reply = oracle.ask(&Value::Null);
    let expected = array(&reply);
    let home = oracle.home.canonicalize().expect("fixture directory");
    let regular = home.join("regular");
    let link = home.join("node");
    let raw = if link.is_symlink() {
        node_binary_from(
            None,
            &[&link],
            |_, info| info.uid(),
            agiw_posix_sys::access_executable,
        )
        .expect("trusted byte-named target")
    } else {
        home.join(OsStr::from_bytes(b"node-\xff"))
    };
    assert_eq!(Value::string(fsdecode(raw.as_os_str())), expected[0]);
    let ordinary = bridge_process(&regular, &raw, &home, 5.0);
    let stdout = [
        regular.as_os_str().as_bytes(),
        b"\n",
        raw.as_os_str().as_bytes(),
        b"\nstatus\n",
    ]
    .concat();
    assert_eq!(ordinary, Ok((0, stdout)));
    for (process, result) in [
        (bridge_process(&raw, &regular, &home, 5.0), &expected[1]),
        (ordinary, &expected[2]),
    ] {
        let actual = match process {
            Ok((code, bytes)) => vec![
                Value::integer(code.into()),
                Value::Array(
                    bytes
                        .into_iter()
                        .map(|b| Value::integer(b.into()))
                        .collect(),
                ),
            ],
            Err(error) => vec![s(error.code), s(error.message)],
        };
        assert_eq!(actual, array(result));
    }
}
