#!/bin/sh
set -eu
root=$(CDPATH= cd -- "$(dirname "$0")" && pwd)
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
find "$root/src/main/java" "$root/src/test/java" -name '*.java' ! -name 'MonitorCoreGradleTest.java' > "$out/sources"
javac --release 17 -encoding UTF-8 -Werror -d "$out/classes" @"$out/sources"
java -cp "$out/classes" suite.agiw.monitor.OverviewTest
java -cp "$out/classes" suite.agiw.monitor.AgingTest
java -cp "$out/classes" suite.agiw.monitor.ClientTest
java -cp "$out/classes" suite.agiw.monitor.FoldTest
python3 - "$root/../app/src/main/res/layout" <<'PY'
import json
import re
import sys
from pathlib import Path
import xml.etree.ElementTree as ET
layout = Path(sys.argv[1]).resolve()
required = {"read", "schematic", "process", "lane", "attachment", "connect", "acceptance", "observed", "detail"}

def ids(path):
    root = ET.parse(path).getroot()
    found = []
    for node in root.iter():
        for key, value in node.attrib.items():
            if key.endswith("id") and value.startswith("@+id/"):
                found.append(value.split("/", 1)[1])
    return found

def check(path, extra, banned):
    found = ids(path)
    if len(found) != len(set(found)):
        raise SystemExit(f"duplicate id in {path.name}")
    missing = required - set(found)
    if missing:
        raise SystemExit(f"{path.name} missing {sorted(missing)}")
    for name in extra:
        if name not in found:
            raise SystemExit(f"{path.name} missing {name}")
    for name in banned:
        if name in found:
            raise SystemExit(f"{path.name} must not include {name}")

check(layout / "activity_inner.xml", {"address"}, set())
check(layout / "activity_cover.xml", set(), {"address"})
for name in ("activity_inner.xml", "activity_cover.xml"):
    text = (layout / name).read_text()
    for needle in ('android:id="@+id/scroller"', 'android:fitsSystemWindows="true"',
                   'android:paddingBottom="24dp"', 'android:isScrollContainer="true"', "<ScrollView"):
        if needle not in text:
            raise SystemExit(f"{name} missing {needle}")
main = Path(sys.argv[1]).parents[1]
activity = main / "java/suite/agiw/monitor/MonitorActivity.java"
manifest = main / "AndroidManifest.xml"
activity_text = activity.read_text()
manifest_text = manifest.read_text()
for needle in ("gate.accepts", "Read cancelled", "adjustResize", "client.cancel", "addressChanged", "gate.begin(raw)"):
    if needle not in activity_text and needle not in manifest_text:
        raise SystemExit("missing safeguard " + needle)
if "gate.accepts" not in activity_text or "Read cancelled" not in activity_text:
    raise SystemExit("activity does not keep the latest read")
if "KEY_RUN" not in activity_text or "shown.lane" not in activity_text or "Face.lane" not in activity_text:
    raise SystemExit("rotation stores the decorated line instead of the board fields")
if "outState.putString(KEY_LANE, text(R.id.lane))" in activity_text:
    raise SystemExit("lane state stores the decorated line")
if "setOnApplyWindowInsetsListener" not in activity_text or "setDecorFitsSystemWindows" not in activity_text:
    raise SystemExit("window insets are not applied")
if "setClipToPadding(folded)" not in activity_text:
    raise SystemExit("a hinge pad does not clip the crease")
if "getCurrentWindowMetrics" not in activity_text:
    raise SystemExit("fold bounds are compared with display pixels")
inner = (layout / "activity_inner.xml").read_text()
cover_text = (layout / "activity_cover.xml").read_text()
if 'android:paddingStart="16dp"' not in inner or 'android:paddingEnd="16dp"' not in inner:
    raise SystemExit("inner screen missing 16dp side inset")
if 'android:paddingStart="12dp"' not in cover_text or 'android:paddingEnd="12dp"' not in cover_text:
    raise SystemExit("cover screen missing 12dp side inset")
android_root = layout.parents[4]
# The web variant is recorded alongside the foundation, not applied to Android.
tokens = json.loads((android_root.parent / "jaryo/tokens.json").read_text())
if tokens.get("surface") != "black-white" or tokens.get("provisionalTypeface") != "Inter":
    raise SystemExit("Android foundation must remain Inter and strict black and white")
variants = tokens.get("variants", {})
if variants.get("android") != {"inherits": "foundation"}:
    raise SystemExit("Android must inherit the foundation, not the web variant")
web = variants.get("web", {})
if (web.get("scope") != "full-observer-web"
        or web.get("fonts") != {"text": "IBM Plex Sans", "figures": "IBM Plex Mono"}
        or web.get("accent") != "#C47A3A"
        or web.get("typeScalePx") != [13, 14, 16, 20, 28, 28]):
    raise SystemExit("web typography/accent contract is missing or unscoped")
# The recorded web accent applies only to the kit/web; Android still inherits the foundation above.
import hashlib
choice_bytes = (android_root.parent / "jaryo/choices.json").read_bytes()
expected_sha = "e902c3e4312026b8b58708f782f4b7959cbe75af4fdb93ef9d17553aca29b1ce"
if (hashlib.sha256(choice_bytes).hexdigest() != expected_sha
        or tokens.get("appliedChoiceFile") != {"name": "jaryo/choices.json", "sha256": expected_sha}
        or tokens.get("chosenFamilyIds") != json.loads(choice_bytes)["choices"]
        or tokens.get("choiceScope") != "jaryo-kit-and-full-observer-web"
        or tokens.get("ownerOverrides", {}).get("F17", {}).get("reason") != "selected Copper for the web accent"):
    raise SystemExit("owner choices or their web-only scope drifted")
for rel in ("app/build.gradle.kts", "monitor-core/build.gradle.kts"):
    gradle = (android_root / rel).read_text()
    if "UTF-8" not in gradle or "JavaCompile" not in gradle:
        raise SystemExit(rel + " does not set JavaCompile UTF-8")
gradle_test = android_root / "monitor-core/src/test/java/suite/agiw/monitor/MonitorCoreGradleTest.java"
gradle_test_text = gradle_test.read_text()
for needle in ("OverviewTest.main", "ClientTest.main", "FoldTest.main", "@Test"):
    if needle not in gradle_test_text:
        raise SystemExit("gradle suite missing " + needle)
if "adjustResize" not in manifest_text:
    raise SystemExit("keyboard does not resize the window")
type_tokens = {
    "@dimen/type_meta", "@dimen/type_ui", "@dimen/type_body",
    "@dimen/type_name", "@dimen/type_title", "@dimen/type_display",
}
tracking_tokens = {"@dimen/tracking_wordmark", "@dimen/tracking_meta"}
for name in ("activity_inner.xml", "activity_cover.xml", "widget_status.xml"):
    text = (layout / name).read_text()
    for size in re.findall(r'android:textSize="([^"]+)"', text):
        if size not in type_tokens:
            raise SystemExit(f"{name} textSize {size} is outside the Jaryo type scale")
    for spacing in re.findall(r'android:letterSpacing="([^"]+)"', text):
        if spacing not in tracking_tokens:
            raise SystemExit(f"{name} letterSpacing {spacing} is outside the Jaryo tracking tokens")
    if "@color/agiw_ink" not in text or "@font/inter_semibold" not in text:
        raise SystemExit(f"{name} drops the Jaryo ink or the Inter semibold cut")
for name in ("colors.xml",):
    for folder in ("values", "values-night"):
        color_file = main / "res" / folder / name
        hexes = sorted(set(re.findall(r"#[0-9A-Fa-f]{3,8}", color_file.read_text())))
        if hexes != ["#000000", "#FFFFFF"]:
            raise SystemExit(f"{folder}/{name} is not strict black and white: {hexes}")
for name in ("activity_inner.xml", "activity_cover.xml"):
    text = (layout / name).read_text()
    if "astra1103" in text or "jaryo-codex" in text:
        raise SystemExit(name + " puts receipts in the main layout")
    if "@dimen/space_7" not in text or "@font/inter_semibold" not in text:
        raise SystemExit(name + " missing type or the 48dp target")
widget = (main / "java/suite/agiw/monitor/StatusWidget.java").read_text()
samsung = (main / "res/xml/samsung_status_widget.xml").read_text()
info = (main / "res/xml/status_widget_info.xml").read_text()
if "com.samsung.android.appwidget.provider" not in manifest_text:
    raise SystemExit("manifest has no Samsung widget metadata")
if 'display="sub_screen"' not in samsung:
    raise SystemExit("Samsung metadata does not name the cover display")
if 'android:minWidth="352dp"' not in info or "keyguard" not in info:
    raise SystemExit("widget provider misses the published Flex Window size or category")
for banned in ("HttpURLConnection", "openConnection", "https://", "http://"):
    if banned in widget:
        raise SystemExit("status widget contacts a network")
if "tools:ignore" in widget or "RemoteViewLayout" in widget:
    raise SystemExit("status widget suppresses RemoteViewLayout instead of using an allowed view")
widget_layout = ET.parse(layout / "widget_status.xml").getroot()
allowed = {"LinearLayout", "FrameLayout", "RelativeLayout", "GridLayout", "TextView", "ImageView", "Button"}
tags = {node.tag.split("}", 1)[-1] for node in widget_layout.iter()}
illegal = sorted(tags - allowed)
if illegal:
    raise SystemExit("widget_status uses views RemoteViews cannot host: " + ", ".join(illegal))
if "View" in tags:
    raise SystemExit("widget_status includes android.view.View")
rule = next(node for node in widget_layout.iter() if node.attrib.get("{http://schemas.android.com/apk/res/android}id") == "@+id/widgetRule")
if rule.attrib.get("{http://schemas.android.com/apk/res/android}importantForAccessibility") != "no":
    raise SystemExit("decorative widget rule is an accessibility target")
process = next(node for node in widget_layout.iter() if node.attrib.get("{http://schemas.android.com/apk/res/android}id") == "@+id/widgetProcess")
if process.attrib.get("{http://schemas.android.com/apk/res/android}maxLines") != "2":
    raise SystemExit("widget process needs two lines for the state word and the time")
if process.attrib.get("{http://schemas.android.com/apk/res/android}ellipsize"):
    raise SystemExit("widget process must not ellipsize the state word or the time")
if process.attrib.get("{http://schemas.android.com/apk/res/android}textSize") != "@dimen/type_title":
    raise SystemExit("widget process text size drifted")
if 'android:minWidth="352dp"' not in info or 'android:minHeight="339dp"' not in info:
    raise SystemExit("widget smallest size is not the published Flex Window size")
client_java = (android_root / "monitor-core/src/main/java/suite/agiw/monitor/ObserverClient.java").read_text()
cancel_at = client_java.find("public void cancel()")
if cancel_at < 0:
    raise SystemExit("observer client has no cancel")
cancel_end = client_java.find("private static void disconnectQuietly", cancel_at)
if cancel_end < 0:
    raise SystemExit("cancel has no quiet disconnect helper")
cancel_body = client_java[cancel_at:cancel_end]
if "new Thread" not in cancel_body or "disconnectQuietly" not in cancel_body:
    raise SystemExit("cancel must disconnect off the caller thread")
if ".disconnect()" in cancel_body:
    raise SystemExit("cancel disconnects on the caller thread")
if "catch (Exception ignored)" not in client_java[cancel_end:client_java.find("public Result getSnapshot", cancel_end)]:
    raise SystemExit("disconnect must not throw into the caller")
for needle in ("setContentDescription(R.id.widgetProcess", "setContentDescription(R.id.widgetConnect",
               "setContentDescription(R.id.widgetDetail", "setContentDescription(R.id.widgetAcceptance",
               "FLAG_IMMUTABLE", "MonitorActivity.class", "Face.widgetProcess", "alarms.set"):
    if needle not in widget:
        raise SystemExit("status widget missing " + needle)
if "FLAG_MUTABLE" in widget or "launchDisplayId" in widget:
    raise SystemExit("status widget opens a mutable or cover-display intent")
if "getData(" in activity_text or "getStringExtra(" in activity_text:
    raise SystemExit("activity reads an intent address")
if 'cleartextTrafficPermitted="false"' not in (main / "res/xml/network_security_config.xml").read_text():
    raise SystemExit("cleartext is permitted")
if manifest_text.count('android:exported="true"') != 2:
    raise SystemExit("unexpected exported component")
if "APPWIDGET_UPDATE" not in manifest_text:
    raise SystemExit("widget has no update action")
print("android layouts: ids and clipping checked")
print("status widget: RemoteViews allowlist, descriptions, and intent checked")
PY
