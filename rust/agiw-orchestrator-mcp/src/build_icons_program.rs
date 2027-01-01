use crate::argparse::{ArgumentParser, Kind, Parsed};
use crate::build_icons::{ico, letters, rgba_limited, square, svg, Glyph, Number::Int, MAX_BYTES};
use crate::inflate::zlib_decompress;
use crate::json::{self, Value};
use crate::peer_link::windows::append_base64;
use crate::process::{executable_list, ChildGuard};
use crate::python_str::{float_from_str, repr, splitlines, universal_newlines, utf8_decode};
use crate::{
    mem_guard_common, once_common, posix_path, service, tool_programs, urandom, worker_service,
};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const INK: &str = "#000000";
const PAPER: &str = "#ffffff";
const TIMEOUT: Duration = Duration::from_secs(120);
type Result<T> = std::result::Result<T, String>;
pub type Run<'a> = dyn FnMut(&[&str]) -> Result<String> + 'a;

// brand/build-icons.py: def main()
fn error(path: &Path, e: io::Error) -> String {
    let (code, message) = mem_guard_common::io_error_parts(&e, Some(path));
    let class = service::os_error_class(code).unwrap_or("OSError");
    format!("{class}: {message}")
}

// brand/build-icons.py: def main()
fn decode(bytes: &[u8]) -> Result<String> {
    utf8_decode(bytes).map_err(|e| format!("UnicodeDecodeError: {e}"))
}

// brand/build-icons.py: def main()
fn path_arg(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| "non-UTF-8 path".into())
}

// brand/build-icons.py: def main()
pub fn run_command(argv: &[&str]) -> Result<String> {
    let (&program, args) = argv.split_first().ok_or("empty command")?;
    let mut command = Command::new(program);
    command.args(args);
    let capture = program == "swift";
    if capture {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
    }
    let paths = executable_list(&command, true);
    let failed = |e| error(Path::new(program), e);
    let mut child =
        ChildGuard(agiw_posix_sys::subprocess::spawn(command, &paths, true).map_err(failed)?);
    let (status, stdout) = if capture {
        let output =
            tool_programs::collect_output(child, None, Instant::now() + TIMEOUT).map_err(failed)?;
        let stdout = decode(&output.stdout)?;
        decode(&output.stderr)?;
        (output.status, stdout)
    } else {
        let status = once_common::wait(&mut child.0, TIMEOUT)
            .map_err(failed)?
            .ok_or_else(|| format!("TimeoutError: {program} timed out"))?;
        (status, String::new())
    };
    if !status.success() {
        let args = argv.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let failure = worker_service::called_process_error(&args, once_common::exit_code(status));
        return Err(format!(
            "subprocess.CalledProcessError: {}",
            failure.message
        ));
    }
    Ok(stdout)
}

// brand/build-icons.py: def main()
fn write(path: &Path, data: impl AsRef<[u8]>) -> Result<()> {
    fs::write(path, data).map_err(|e| error(path, e))
}

// brand/build-icons.py: def main()
fn read(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).map_err(|e| error(path, e))
}

// brand/build-icons.py: def main()
fn mkdir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).map_err(|e| error(path, e))
}

// brand/build-icons.py: def main()
fn write_json(path: &Path, value: &Value, indent: usize) -> Result<()> {
    let options = json::Dumps {
        indent: Some(indent),
        ..json::DUMPS_INDENT_1
    };
    write(path, json::dumps(value, options) + "\n")
}

// brand/build-icons.py: def outlines(font)
fn outlines(brand: &Path, font: &str, run: &mut Run<'_>) -> Result<()> {
    let tool = brand.join("tools/outline-text.swift");
    let mut data = Value::object(vec![
        (
            "font",
            Value::string("Inter SemiBold 4.1 (SIL Open Font License 1.1)"),
        ),
        ("size", Value::integer(1000)),
        ("trackingEm", Value::Float(0.02)),
    ]);
    for text in ["AG", "AGIW"] {
        let output = run(&["swift", path_arg(&tool)?, font, text, "1000", "0.02"])?;
        let lines = splitlines(&output);
        let missing = "IndexError: list index out of range";
        let mut values = lines.first().ok_or(missing)?.split_whitespace().map(|v| {
            float_from_str(v).map(Value::Float).ok_or_else(|| {
                format!("ValueError: could not convert string to float: {}", repr(v))
            })
        });
        let width = values
            .next()
            .ok_or("ValueError: not enough values to unpack (expected 2, got 0)")??;
        let height = values
            .next()
            .ok_or("ValueError: not enough values to unpack (expected 2, got 1)")??;
        if values.next().transpose()?.is_some() {
            return Err("ValueError: too many values to unpack (expected 2)".into());
        }
        data.set(
            text,
            Value::object(vec![
                ("width", width),
                ("height", height),
                ("d", Value::string(*lines.get(1).ok_or(missing)?)),
            ]),
        );
    }
    write_json(&brand.join("glyphs.json"), &data, 1)
}

// brand/build-icons.py: def main()
fn field<'a>(value: &'a Value, key: &'static str) -> Result<&'a Value> {
    crate::inference_stats::required(value, key).map_err(|e| match e {
        crate::inference_stats::StatsError::TypeError(message) => format!("TypeError: {message}"),
        _ => format!("KeyError: '{key}'"),
    })
}

// brand/build-icons.py: def letters(glyph, cx, cy, width, fill)
fn glyph(value: &Value) -> Result<Glyph> {
    let number = |key| {
        let n = field(value, key)?;
        mem_guard_common::number(Some(n))
            .ok_or_else(|| format!("TypeError: expected numeric {key}"))
    };
    let width = number("width")?;
    if width == 0.0 {
        return Err("ZeroDivisionError: float division by zero".into());
    }
    Ok(Glyph {
        width,
        height: number("height")?,
        d: mem_guard_common::py_str(Some(field(value, "d")?)),
    })
}

// brand/build-icons.py: def render(source, out, w, h=None)
fn render(run: &mut Run<'_>, source: &Path, out: &Path, w: i64, h: Option<i64>) -> Result<()> {
    mkdir(out.parent().ok_or("missing output directory")?)?;
    let h = h.filter(|&h| h != 0).unwrap_or(w);
    run(&[
        "rsvg-convert",
        "-w",
        &w.to_string(),
        "-h",
        &h.to_string(),
        "-o",
        path_arg(out)?,
        path_arg(source)?,
    ])?;
    Ok(())
}

// brand/build-icons.py: def main()
fn masters(root: &Path, ag: &Glyph, agiw: &Value) -> Result<()> {
    let brand = root.join("brand");
    write(
        &brand.join("agiw-mark.svg"),
        square(ag, Int(1024), 0.6, INK, PAPER, None),
    )?;
    let agiw = glyph(agiw)?;
    for (name, fg, bg) in [("light", INK, PAPER), ("dark", PAPER, INK)] {
        let body = format!(
            r#"<rect width="1200" height="400" fill="{bg}"/>{}"#,
            letters(&agiw, 600.0, 200.0, 960.0, fg)
        );
        write(
            &brand.join(format!("agiw-wordmark-on-{name}.svg")),
            svg((Int(1200), Int(400)), &body, "AGIW"),
        )?;
    }
    let body = format!(
        r#"<rect x="100" y="100" width="824" height="824" rx="185" fill="{INK}"/>{}"#,
        letters(ag, 512.0, 512.0, 470.0, PAPER)
    );
    write(
        &brand.join("agiw-app-icon-macos.svg"),
        svg((Int(1024), Int(1024)), &body, "AGIW"),
    )?;
    write(
        &root.join("jaryo/marks/favicon.svg"),
        square(ag, Int(32), 0.72, INK, PAPER, None),
    )
}

// brand/build-icons.py: def main()
fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    mkdir(to)?;
    for entry in fs::read_dir(from).map_err(|e| error(from, e))? {
        let entry = entry.map_err(|e| error(from, e))?;
        let dest = to.join(entry.file_name());
        let source = entry.path();
        if source.is_dir() {
            copy_dir(&source, &dest)?;
        } else {
            fs::copy(&source, &dest).map_err(|e| error(&dest, e))?;
        }
    }
    Ok(())
}

fn publish_catalog(staged: &Path, appiconset: &Path, backup: &Path) -> Result<()> {
    let parent = appiconset.parent().unwrap();
    mkdir(parent)?;
    let folder = urandom::mkdtemp_in("tmp", parent)
        .map_err(|(e, path)| error(path.as_deref().unwrap_or(parent), e))?;
    let ready = folder.join("AppIcon.appiconset");
    let publish = (|| {
        copy_dir(staged, &ready)?;
        if backup.try_exists().map_err(|e| error(backup, e))? {
            fs::remove_dir_all(backup).map_err(|e| error(backup, e))?;
        }
        let previous = appiconset.try_exists().map_err(|e| error(appiconset, e))?;
        if previous {
            fs::rename(appiconset, backup).map_err(|e| error(appiconset, e))?;
        }
        if let Err(e) = fs::rename(&ready, appiconset) {
            if previous {
                fs::rename(backup, appiconset).map_err(|e| error(backup, e))?;
            }
            return Err(error(appiconset, e));
        }
        if previous {
            fs::remove_dir_all(backup).map_err(|e| error(backup, e))?;
        }
        Ok(())
    })();
    let cleanup = fs::remove_dir_all(&folder);
    publish?;
    cleanup.map_err(|e| error(&folder, e))
}

// brand/build-icons.py: def main()
fn macos(root: &Path, tmp: &Path, ag: &Glyph, run: &mut Run<'_>) -> Result<()> {
    let master = root.join("brand/agiw-app-icon-macos.svg");
    let iconset = tmp.join("AppIcon.iconset");
    let staged = tmp.join("AppIcon.appiconset");
    let appiconset = root.join("wrapper-patch/app-icon/AppIcon.appiconset");
    let backup = appiconset.with_extension("appiconset.previous");
    if appiconset.is_symlink() || backup.is_symlink() {
        return Err("OSError: Cannot call rmtree on a symbolic link".into());
    }
    for path in [&appiconset, &backup] {
        if path.try_exists().map_err(|e| error(path, e))? && !path.is_dir() {
            return Err("NotADirectoryError: Expected an icon catalog directory".into());
        }
    }
    if backup.try_exists().map_err(|e| error(&backup, e))?
        && !appiconset.try_exists().map_err(|e| error(&appiconset, e))?
    {
        fs::rename(&backup, &appiconset).map_err(|e| error(&backup, e))?;
    }
    let mut images = Vec::new();
    for base in [16, 32, 128, 256, 512] {
        let size = format!("{base}x{base}");
        for (scale, suffix) in [(1, ""), (2, "@2x")] {
            let name = format!("icon_{size}{suffix}.png");
            render(run, &master, &iconset.join(&name), base * scale, None)?;
            render(run, &master, &staged.join(&name), base * scale, None)?;
            images.push(Value::object(vec![
                ("size", Value::string(size.clone())),
                ("idiom", Value::string("mac")),
                ("filename", Value::string(name)),
                ("scale", Value::string(format!("{scale}x"))),
            ]));
        }
    }
    let info = Value::object(vec![
        ("version", Value::integer(1)),
        ("author", Value::string("xcode")),
    ]);
    let contents = Value::object(vec![("images", Value::Array(images)), ("info", info)]);
    write_json(&staged.join("Contents.json"), &contents, 2)?;
    for base in [16, 32, 128, 256, 512] {
        for suffix in ["", "@2x"] {
            let name = format!("icon_{base}x{base}{suffix}.png");
            if !staged.join(&name).is_file() {
                return Err("icon catalog replacement is incomplete".into());
            }
        }
    }
    if !staged.join("Contents.json").is_file() {
        return Err("icon catalog replacement is incomplete".into());
    }
    publish_catalog(&staged, &appiconset, &backup)?;
    let mac = root.join("brand/macos");
    mkdir(&mac)?;
    run(&[
        "iconutil",
        "-c",
        "icns",
        path_arg(&iconset)?,
        "-o",
        path_arg(&mac.join("AppIcon.icns"))?,
    ])?;
    let bar = tmp.join("bar.svg");
    write(
        &bar,
        svg(
            (Int(22), Int(16)),
            &letters(ag, 11.0, 8.0, 18.0, INK),
            "AGIW",
        ),
    )?;
    render(run, &bar, &mac.join("MenuBarMark.png"), 22, Some(16))?;
    render(run, &bar, &mac.join("MenuBarMark@2x.png"), 44, Some(32))
}

// brand/build-icons.py: def main()
fn android(root: &Path, tmp: &Path, ag: &Glyph, run: &mut Run<'_>) -> Result<()> {
    let res = root.join("android/app/src/main/res");
    let launcher = tmp.join("launcher.svg");
    let foreground = tmp.join("foreground.svg");
    write(&launcher, square(ag, Int(1024), 0.6, INK, PAPER, None))?;
    write(
        &foreground,
        svg(
            (Int(1024), Int(1024)),
            &letters(ag, 512.0, 512.0, 1024.0 * 0.42, PAPER),
            "AGIW",
        ),
    )?;
    for (bucket, size, fg) in [
        ("mdpi", 48, 108),
        ("hdpi", 72, 162),
        ("xhdpi", 96, 216),
        ("xxhdpi", 144, 324),
        ("xxxhdpi", 192, 432),
    ] {
        let dir = res.join(format!("mipmap-{bucket}"));
        render(run, &launcher, &dir.join("ic_launcher.png"), size, None)?;
        render(
            run,
            &foreground,
            &dir.join("ic_launcher_foreground.png"),
            fg,
            None,
        )?;
    }
    let adaptive = res.join("mipmap-anydpi-v26");
    mkdir(&adaptive)?;
    write(
        &adaptive.join("ic_launcher.xml"),
        r#"<?xml version="1.0" encoding="utf-8"?>
<adaptive-icon xmlns:android="http://schemas.android.com/apk/res/android">
    <background android:drawable="@android:color/black"/>
    <foreground android:drawable="@mipmap/ic_launcher_foreground"/>
    <monochrome android:drawable="@mipmap/ic_launcher_foreground"/>
</adaptive-icon>
"#,
    )
}

// brand/build-icons.py: def ico(pngs, out)
fn write_ico(tmp: &Path, state: &str, out: &Path) -> Result<()> {
    let mut images = Vec::new();
    for px in [16, 32] {
        let path = tmp.join(format!("tray-{state}-{px}.png"));
        let mut png = Vec::new();
        File::open(&path)
            .and_then(|file| file.take(MAX_BYTES as u64 + 1).read_to_end(&mut png))
            .map_err(|e| error(&path, e))?;
        images.push(rgba_limited(&png, path_arg(&path)?, zlib_decompress)?);
    }
    let bytes = ico(&images)?;
    mkdir(out.parent().ok_or("missing icon directory")?)?;
    write(out, bytes)
}

// brand/build-icons.py: def main()
fn windows(root: &Path, tmp: &Path, ag: &Glyph, run: &mut Run<'_>) -> Result<()> {
    const BEGIN: &str = "# BEGIN generated tray icons";
    const END: &str = "# END generated tray icons";
    let dir = root.join("brand/windows");
    let mut block =
        format!("{BEGIN} (brand/build-icons.py; do not edit by hand)\r\n$TrayIconData = @{{");
    for (state, tile, letter, frame) in [
        ("ok", INK, PAPER, None),
        ("live", PAPER, INK, Some("edge")),
        ("warn", INK, PAPER, Some("solid")),
        ("muted", INK, PAPER, Some("dashed")),
    ] {
        for px in [16, 32] {
            let src = tmp.join(format!("tray-{state}-{px}.svg"));
            write(&src, square(ag, Int(px), 0.66, tile, letter, frame))?;
            render(run, &src, &src.with_extension("png"), px, None)?;
        }
        let out = dir.join(format!("tray-{state}.ico"));
        write_ico(tmp, state, &out)?;
        block.push_str(&format!("\r\n    {state} = '"));
        append_base64(&mut block, &read(&out)?);
        block.push('\'');
    }
    block.push_str(&format!("\r\n}}\r\n{END}"));
    let script = root.join("windows/agiw-monitor.ps1");
    let text = decode(&read(&script)?)?;
    let (Some(start), Some(end)) = (text.find(BEGIN), text.find(END)) else {
        return Err("agiw-monitor.ps1 has no generated tray icon block".into());
    };
    let before = &text[..start];
    let after = &text[end + END.len()..];
    write(&script, format!("{before}{block}{after}"))?;
    write_ico(tmp, "ok", &dir.join("agiw.ico"))
}

// brand/build-icons.py: def main()
fn build(root: &Path, font: Option<&str>, run: &mut Run<'_>) -> Result<()> {
    let brand = root.join("brand");
    if let Some(path) = font {
        outlines(&brand, &posix_path::pure(path), run)?;
    }
    let text = universal_newlines(&decode(&read(&brand.join("glyphs.json"))?)?);
    let data =
        json::decode_with_message(&text, json::LOADS, false).map_err(|(code, message)| {
            let name = match code {
                "VALUEERROR" => "ValueError",
                "RECURSIONERROR" => "RecursionError",
                _ => "json.decoder.JSONDecodeError",
            };
            format!("{name}: {message}")
        })?;
    let ag = field(&data, "AG")?;
    let agiw = field(&data, "AGIW")?;
    let parent = urandom::gettempdir().map_err(|e| e.to_string())?;
    let tmp = urandom::mkdtemp_in("tmp", &parent)
        .map_err(|(e, path)| error(path.as_deref().unwrap_or(&parent), e))?;
    let result = (|| {
        let ag = glyph(ag)?;
        masters(root, &ag, agiw)?;
        macos(root, &tmp, &ag, run)?;
        android(root, &tmp, &ag, run)?;
        windows(root, &tmp, &ag, run)
    })();
    fs::remove_dir_all(&tmp).map_err(|e| error(&tmp, e))?;
    result
}

// brand/build-icons.py: def main()
pub fn main(root: &Path, argv: &[String], run: &mut Run<'_>) -> Result<(u8, String, String)> {
    let mut parser = ArgumentParser::new("build-icons.py", None);
    parser.add_argument(&["--font"], Kind::Store);
    match parser.parse_args(argv, std::env::var("COLUMNS").ok().as_deref()) {
        Parsed::Exit {
            code,
            stdout,
            stderr,
        } => Ok((code, stdout, stderr)),
        Parsed::Namespace(args) => {
            build(root, args.get("font").and_then(|v| v.as_str()), run)?;
            Ok((0, String::new(), String::new()))
        }
    }
}
