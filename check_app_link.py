"""Link the Mac packagers' frozen Swift inputs without running either script.

This extracts a limited set of literal shell constructs. It cannot tell whether
a command is reachable or model arbitrary expansions and runtime overrides.
test_build_architecture compares the extracted commands with fake xcrun calls
on the tested paths. Neither check verifies signing, installation or app launch.
"""

import argparse
import os
import re
import resource
import shlex
import subprocess
import sys
from collections import defaultdict
from pathlib import Path

from freeze_build_inputs import freeze_inputs

TREES = {"monitor-app/Core", "monitor-app/App", "monitor-app/Screens"}
HELPER = "JevKeychain.swift"


def one(pattern, text, label):
    matches = re.findall(pattern, text, re.MULTILINE)
    if len(matches) != 1:
        raise ValueError(f"Expected exactly one {label}, found {len(matches)}")
    return matches[0]


def words(line):
    parts = shlex.split(line, comments=True)
    for part in parts:
        if "$" in part and f'"{part}"' not in line:
            raise ValueError(f"Expected a double-quoted expansion: {part}")
    return parts


def array(text, name):
    return words(one(rf"^[ \t]*{name}=\(([^()]*)\)$", text, name))


def freeze_paths(text):
    if "namespace['freeze_inputs'](root, sys.argv[2], sys.argv[3:])" not in text.splitlines():
        raise ValueError("Expected the freezer to receive all input arguments")
    args = one(r"""^\S+ - "\$project_dir" "\$input_dir" (.+) <<'PYFREEZE'$""", text, "freeze invocation")
    items = words(args)
    if items == ["${build_inputs[@]}"]:
        items = array(text, "build_inputs")
    if items.count("${swift_sources[@]}") != 1 or items.count(HELPER) != 1:
        raise ValueError("Freeze must include the complete Swift trees and helper exactly once")
    paths = []
    for word in items:
        match = re.fullmatch(r"\$\{(\w+)\[@\]\}", word)
        if match:
            paths.extend(array(text, match[1]))
        else:
            paths.append(word)
    additions = re.findall(r"^[ \t]*(\w+)\+=\(([^()]*)\)$", text, re.MULTILINE)
    for name, values in additions:
        if name == "resources" and words(values) == ["pyproject.toml"]:
            continue
        if name in {"resources", "build_inputs", "swift_sources", "legal_files", "rust_inputs", "rust_sources"}:
            raise ValueError(f"Unsupported additional freeze inputs: {name}+=({values})")
    for path in paths:
        if not re.fullmatch(r"[\w./@-]+", path) or Path(path).is_absolute() or ".." in Path(path).parts:
            raise ValueError(f"Unsupported freeze input: {path!r}")
    return paths


def swift_files(text, inputs):
    trees = array(text, "swift_sources")
    if set(trees) != TREES or len(trees) != len(TREES):
        raise ValueError(f"Expected exactly the three production Swift directories, got {trees}")
    loop = one(r"^swift_files=\(\)\n[\s\S]*?^done$", text, "Swift inventory loop")
    lines = [line.strip() for line in loop.splitlines()]
    if lines != [
        "swift_files=()",
        'for directory in "${swift_sources[@]}"; do',
        'LC_ALL=C find -s "$input_dir/$directory" -type f -name \'*.swift\' -print0 > "$stage_dir/swift-files"',
        'if [[ ! -s "$stage_dir/swift-files" ]]; then',
        'echo "No frozen Swift sources in $directory" >&2',
        "exit 2",
        "fi",
        "while IFS= read -r -d '' file; do",
        'swift_files+=("$file")',
        'done < "$stage_dir/swift-files"',
        "done",
    ]:
        raise ValueError("Unsupported Swift inventory loop")
    for line in text.replace(loop, "", 1).splitlines():
        if re.search(r"\bswift_files\b", line) and not line.strip().startswith(
            ("xcrun swiftc ", "manifest_inputs=(", "#")
        ):
            raise ValueError(f"Unexpected use of swift_files: {line}")
    files = []
    for tree in trees:
        directory = inputs / tree
        # BSD find -s sorts siblings before descending into each directory.
        found = sorted(
            (p for p in directory.rglob("*.swift") if p.is_file()),
            key=lambda p: tuple(part.encode("utf-8") for part in p.relative_to(directory).parts),
        )
        if not found:
            raise ValueError(f"No frozen Swift sources in {tree}")
        files.extend(found)
    return files


def compiler_command(text, line, inputs, files):
    parts = words(line)
    if parts[-2:] not in (
        ["-o", "$stage_app/Contents/MacOS/InferenceMonitor"],
        ["-o", "$stage_app/Contents/MacOS/JevKeychain"],
    ):
        raise ValueError(f"Unsupported swiftc output: {line}")
    name = Path(parts[-1]).name
    argv = parts[:2]
    sources = []
    args = iter(parts[2:-2])
    for arg in args:
        if arg in ("-O", "-warnings-as-errors"):
            argv.append(arg)
        elif arg in ("-target", "-framework"):
            value = next(args, "")
            if value.startswith("$arch-"):
                arch = one(r"^arch=(\w+)$", text, "release architecture")
                value = value.replace("$arch-", arch + "-")
            if not re.fullmatch(r"[\w.-]+", value) or value.startswith("-"):
                raise ValueError(f"Invalid {arg} value: {value!r}")
            argv.extend([arg, value])
        elif arg == "${swift_files[@]}":
            sources.extend(files)
            argv.extend(map(str, files))
        elif arg.startswith("$input_dir/") and arg.endswith(".swift"):
            source = inputs / arg.removeprefix("$input_dir/")
            sources.append(source)
            argv.append(str(source))
        else:
            raise ValueError(f"Unsupported swiftc argument: {arg!r}")
    if any(argv.count(flag) != 1 for flag in ("-target", "-O", "-warnings-as-errors")):
        raise ValueError(f"Expected one target, optimization and warnings as errors: {line}")
    target = argv[argv.index("-target") + 1]
    if not re.fullmatch(r"\w+-apple-macosx\d+\.\d+", target):
        raise ValueError(f"Unsupported target: {target}")
    output = inputs.parent / target / name
    return output, sources, [*argv, "-o", str(output)]


def compile_plan(text, inputs):
    files = swift_files(text, inputs)
    frozen = {p for p in inputs.rglob("*.swift") if p.is_file()}
    difference = frozen ^ {*files, inputs / HELPER}
    if difference:
        raise ValueError(f"Unexpected or missing frozen Swift files: {sorted(difference)}")
    commands = {}
    targets = defaultdict(set)
    for line in text.splitlines():
        if not re.search(r"\bswiftc\b", line) or line.lstrip().startswith("#"):
            continue
        if not line.strip().startswith("xcrun swiftc "):
            if "xcrun --find swiftc" in line or "xcrun swiftc --version" in line:
                continue
            raise ValueError(f"Unsupported compiler invocation: {line}")
        output, sources, argv = compiler_command(text, line, inputs, files)
        if output in commands:
            raise ValueError(f"Duplicate swiftc output: {output}")
        expected = {inputs / HELPER} if output.name == "JevKeychain" else set(files)
        actual = set(sources)
        if actual - frozen:
            raise ValueError(f"{output.name}: compiled but not frozen: {sorted(actual - frozen)}")
        if expected - actual:
            raise ValueError(f"{output.name}: frozen but not compiled: {sorted(expected - actual)}")
        if actual - expected or len(sources) != len(actual):
            raise ValueError(f"{output.name}: unexpected or duplicate Swift source in {line}")
        commands[output] = argv
        targets[output.parent.name].add(output.name)
    if not commands or any(names != {"InferenceMonitor", "JevKeychain"} for names in targets.values()):
        raise ValueError("Expected monitor and helper swiftc commands for each target")
    return commands


def read_plan(script, stage):
    text = script.read_text().replace("\\\n", "")
    inputs = stage / "inputs"
    paths = freeze_paths(text)
    # The freezer retains a descriptor for every input until the copy finishes.
    limit = resource.getrlimit(resource.RLIMIT_NOFILE)
    if 0 <= limit[0] < 1024:
        resource.setrlimit(resource.RLIMIT_NOFILE, (1024, limit[1]))
    try:
        root = os.open(script.parent, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            freeze_inputs(root, inputs, paths)
        finally:
            os.close(root)
    finally:
        if 0 <= limit[0] < 1024:
            resource.setrlimit(resource.RLIMIT_NOFILE, limit)
    return compile_plan(text, inputs)


def link(output, argv, work):
    output.parent.mkdir(exist_ok=True)
    env = dict(os.environ, TMPDIR=str(work), CLANG_MODULE_CACHE_PATH=str(work / "modules"))
    sys.stdout.write(shlex.join(argv) + "\n")
    sys.stdout.flush()
    subprocess.run(argv, cwd=work, env=env, check=True)
    if output.is_symlink() or not output.is_file() or not os.access(output, os.X_OK):
        raise ValueError(f"Missing linked executable: {output}")
    arch, minimum = output.parent.name.split("-apple-macosx")
    actual = subprocess.check_output(["lipo", "-archs", output], text=True).strip()
    headers = subprocess.check_output(["otool", "-l", output], text=True)
    versions = re.findall(r"^\s*minos\s+(\S+)", headers, re.MULTILINE)
    if actual != arch or versions != [minimum]:
        raise ValueError(f"{output}: unexpected architecture {actual} or minimum macOS {versions}")
    sys.stdout.write(f"PASS {output}\n")


def check(checkout, work):
    if os.path.lexists(work):
        raise FileExistsError(f"Work directory already exists: {work}")
    work = work.resolve()
    if any(parent.exists() and parent.samefile(checkout) for parent in work.parents):
        raise ValueError("Work directory must be outside the checkout")
    if any(part.lower().endswith(".app") for part in work.parts):
        raise ValueError("Work directory cannot be an app bundle or inside one")
    roots = (os.environ.get("TMPDIR"), os.environ.get("RUNNER_TEMP"))
    if not any(Path(root).resolve() in work.parents for root in roots if root):
        raise ValueError("Work directory must be inside TMPDIR or RUNNER_TEMP")
    work.mkdir(mode=0o700)
    try:
        plans = {}
        for script in ("build.sh", "package-release.sh"):
            stage = work / script
            stage.mkdir()
            plans.update(read_plan(checkout / script, stage))
    except (OSError, ValueError) as error:
        raise ValueError(f"{script}: {error}") from error
    for output, argv in plans.items():
        link(output, argv, work)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("checkout", type=Path, nargs="?", default=Path(__file__).resolve().parent)
    parser.add_argument("workdir", type=Path, help="New directory under TMPDIR or RUNNER_TEMP, outside the checkout")
    args = parser.parse_args()
    try:
        check(args.checkout, args.workdir)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"FAIL {error}")
