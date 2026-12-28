package suite.agiw.monitor;

import java.nio.file.Files;
import java.nio.file.Path;

public final class OverviewTest {
    public static void main(String[] args) throws Exception {
        check(Overview.word(false, true, false, false, false, false, false) == Overview.Word.UNKNOWN, "no snapshot");
        check(Overview.word(true, true, false, false, false, false, true) == Overview.Word.UNKNOWN, "unsettled is not idle");
        check(Overview.word(true, true, false, false, false, true, false) == Overview.Word.BLOCKED, "blocked");
        check(Overview.word(true, true, false, false, false, false, false) == Overview.Word.IDLE, "fresh quiet");
        check(Overview.word(true, false, false, false, true, false, false) == Overview.Word.STALE, "stale feed");
        check(Overview.word(true, true, false, false, true, true, true) == Overview.Word.RUNNING, "live wins");
        check(!Acceptance.passClaimed(), "no pass");
        check(Acceptance.LINE.contains("ROLLBACK OPEN"), "rollback open");
        // Reflection reads the class-file constant. A direct Acceptance.LINE
        // use is inlined, so a UTF-8 test compile would hide a Cp1252 miscompile.
        String rendered;
        try {
            rendered = (String) Acceptance.class.getField("LINE").get(null);
        } catch (ReflectiveOperationException ex) {
            throw new AssertionError("acceptance line", ex);
        }
        check(rendered.indexOf('\u00B7') >= 0, "rendered acceptance contains U+00B7");
        check(rendered.indexOf('\u00C2') < 0 && rendered.indexOf('\u00C3') < 0, "rendered acceptance is not mojibake");
        check(rendered.equals(Board.none("No address").acceptance), "board renders the acceptance line");
        check(Acceptance.MAC_ASTRA.startsWith("astra1103-mac-A"), "mac receipt");
        check(Acceptance.MAC_DESK.contains("DESK"), "desk receipt");
        check(Acceptance.MAC_SYNC.contains("SYNC"), "sync receipt");
        check(Acceptance.PC_AND.contains("AND"), "android contract receipt");
        check(Acceptance.PC_WIN.contains("WIN"), "windows receipt");
        check(Acceptance.MAC_UNSIGNED.contains("317") == false && Acceptance.MAC_UNSIGNED.contains("evening-unsigned"), "unsigned is not this head");
        check(Acceptance.MAC_UNSIGNED_JEV.contains("115509"), "unsigned jev");
        check(Acceptance.PC_NODE.contains("pc-win-node"), "pc node");
        check(Acceptance.MAC_ANDJAVA.contains("ANDJAVA"), "andjava");
        check(Surface.compact(720, 748), "square window");
        check(!Surface.compact(1080, 2640), "tall window");
        check(!Surface.compact(1, Integer.MAX_VALUE), "overflow is not square");
        check(Surface.compact(Integer.MAX_VALUE, Integer.MAX_VALUE), "max square");
        check(!Surface.compact(0, 748), "empty side");
        check(Overview.word(true, true, true, false, true, false, false) == Overview.Word.STALE, "paused beats live");
        check(Overview.word(true, true, false, false, false, true, true) == Overview.Word.BLOCKED, "blocked beats unsettled");
        check(Overview.word(false, true, false, false, true, true, false) == Overview.Word.UNKNOWN, "no snapshot");
        check(Overview.word(true, true, false, true, false, false, false) == Overview.Word.IDLE, "fictional quiet");
        check(!Surface.fullyVisible(700, 748, 748, 12, 24, 0), "edge line is clipped");
        check(Surface.fullyVisible(680, 710, 748, 12, 24, 0), "line above the pad");
        check(Surface.fullyVisible(700, 748, 748, 12, 24, 40), "scroll clears the edge");
        check(!Surface.fullyVisible(10, 10, 748, 0, 0, 0), "empty line");
        check(Acceptance.notes().contains("Not a pass"), "receipts are not a pass");
        check(Acceptance.notes().contains("ROLLBACK"), "receipts keep rollback");
        Path sample = Files.createTempFile("agiw-sample", ".txt");
        Board idle = Board.read("{\"schemaVersion\":1,\"observedAt\":\"2026-11-06T20:00:00Z\",\"pipeline\":{\"status\":\"idle\",\"pipelines\":[]}}", java.time.Instant.parse("2026-11-06T20:00:00Z"));
        SampleStore.write(sample, idle, 1_000L);
        check(Files.readString(sample).equals("version=1\nsavedAt=1000\nprocess=IDLE\nlane=NOT MEASURED\nattachment=NO RUN\nrunId=not reported\ndetail=IDLE\nconnect=SAMPLE\nobserved=2026-11-06T20:00:00Z\n"), "stored format and words");
        check(idle.process.equals("IDLE") && idle.connect.equals("SAMPLE") && idle.detail.equals("IDLE"), "fresh payload words");
        long observedAt = java.time.Instant.parse(idle.observed).toEpochMilli();
        SampleStore.write(sample, idle, observedAt);
        check(SampleStore.present(sample, observedAt + 30_000L).process.equals("IDLE"), "stored age 30 seconds remains fresh");
        Board expired = SampleStore.present(sample, observedAt + 30_001L);
        check(expired.process.equals("STALE") && expired.detail.equals("Last sample is old. This widget did not read again."), "stored expiry words");
        check(SampleStore.present(sample, observedAt).process.equals("IDLE"), "fresh stored sample");
        check(SampleStore.present(sample, observedAt + 40_000L).process.equals("STALE"), "old stored sample is not read again");
        String literal = "C:\\reports\\data \\n \\r \\\\server\\share end\\";
        String lines = "one\ntwo\rthree\r\nfour\\\nconnect=NONE\nversion=1";
        SampleStore.write(sample, Board.stored(idle.process, idle.lane, idle.attachment, literal, lines, idle.connect, idle.observed), observedAt);
        Board restored = SampleStore.present(sample, observedAt);
        check(restored.detail.equals(lines) && restored.connect.equals("SAMPLE"), "line breaks round trip within a field");
        check(restored.runId.equals(literal), "literal backslashes round trip");
        check(Files.readString(sample).startsWith("version=2\n"), "escaped sample is version 2");
        check(Files.readString(sample).lines().count() == 9, "each stored field stays on one line");
        for (String path : new String[] {"C:\\temp\\file.txt", "foo\\bar", "\\\\server\\share", "end\\"}) {
            SampleStore.write(sample, Board.stored(idle.process, idle.lane, idle.attachment, path, idle.detail, idle.connect, idle.observed), observedAt);
            check(Files.readString(sample).startsWith("version=1\n"), "plain backslashes stay version 1");
            check(SampleStore.present(sample, observedAt).runId.equals(path), "version 1 round trip");
        }
        Files.writeString(sample, "version=1\nsavedAt=" + observedAt + "\nprocess=IDLE\nrunId=C:\\reports\\data\ndetail=\\\\server\\share a\\\\b c\\nd e\\r\nconnect=SAMPLE\nobserved=" + idle.observed + "\n");
        Board legacy = SampleStore.present(sample, observedAt);
        check(legacy.runId.equals("C:\\reports\\data"), "version 1 keeps backslashes");
        check(legacy.detail.equals("\\\\server\\share a\\\\b c\nd e\\r"), "version 1 keeps the old decoding");
        Files.writeString(sample, "version=3\nsavedAt=" + observedAt + "\nprocess=IDLE\nconnect=SAMPLE\n");
        check(SampleStore.present(sample, observedAt).detail.equals("No sample yet"), "unknown version is not read");
        SampleStore.write(sample, Board.disconnected("Observer did not answer"), 1_000L);
        Board down = SampleStore.present(sample, 90_000L);
        check(down.connect.equals("DISCONNECTED"), "stored disconnect");
        check(down.process.equals("UNKNOWN"), "stored disconnect is not idle");
        check(SampleStore.present(Board.stored("IDLE", "NOT MEASURED", "NO RUN", "not reported", "", "NONE", "not reported"), 1_000L, 90_000L).process.equals("UNKNOWN"), "closed idle is not idle");
        check(SampleStore.present(Board.stored("RUNNING", "INVENTORY", "NO RUN", "not reported", "", "DISCONNECTED", "not reported"), 1_000L, 1_000L).process.equals("UNKNOWN"), "disconnect is not running");
        check(SampleStore.present(Board.stored("IDLE", "NOT MEASURED", "NO RUN", "not reported", "", "REFUSED", "not reported"), 1_000L, 1_000L).process.equals("UNKNOWN"), "refused is not idle");
        Board ahead = SampleStore.present(idle, observedAt, observedAt - 1L);
        check(ahead.process.equals("STALE"), "future sample is not idle");
        check(!ahead.process.equals("IDLE"), "future sample word");
        SampleStore.write(sample, idle, observedAt);
        String partial = Files.readString(sample).lines().filter(line -> !line.startsWith("connect=")).reduce("", (left, right) -> left + right + "\n");
        Files.writeString(sample, partial);
        Board missingConnect = SampleStore.present(sample, 1_000L);
        check(missingConnect.connect.equals("NONE"), "missing connect");
        check(missingConnect.process.equals("UNKNOWN"), "missing connect is not idle");
        Files.deleteIfExists(sample);
        check(!Surface.motion(0f), "reduced motion");
        check(Surface.motion(1f), "motion allowed");
        Board face = Board.stored("RUNNING", "INVENTORY", "UNATTACHED", "run-1", "RUNNING", "SAMPLE", "2026-11-06T20:00:00Z");
        check(Face.lane(true, face).equals("LANE  INVENTORY"), "cover lane prefix");
        check(Face.lane(false, face).equals("INVENTORY"), "inner lane is the field");
        check(Face.attachment(true, face).equals("ATTACH  UNATTACHED"), "cover attach");
        check(Face.attachment(false, face).equals("UNATTACHED  run-1"), "inner attach keeps the run id");
        check(Face.connect(true, face).equals("CONNECT  SAMPLE"), "cover connect");
        check(Face.connect(false, face).equals("SAMPLE"), "inner connect");
        Board kept = Board.stored(face.process, face.lane, face.attachment, face.runId, face.detail, face.connect, face.observed);
        check(Face.lane(false, kept).equals("INVENTORY"), "inner after cover does not keep the prefix");
        check(Face.attachment(false, kept).equals("UNATTACHED  run-1"), "run id survives the short window");
        check(!Face.lane(true, kept).contains("LANE  LANE"), "cover prefix is not doubled");
        java.time.Instant boardNow = java.time.Instant.parse("2026-12-27T12:00:00Z");
        String boardAt = boardNow.toString();
        String idleHead = "{\"schemaVersion\":1,\"observedAt\":\"" + boardAt
                + "\",\"pipeline\":{\"status\":\"idle\",\"pipelines\":[]},";
        Board unsettledJobs = Board.read("{\"schemaVersion\":1,\"observedAt\":\"" + boardAt
                + "\",\"pipeline\":{\"status\":\"idle\",\"pipelines\":[]},\"windowsJobs\":{\"unsettled\":1,\"inFlight\":[],\"liveAvailable\":true,\"complete\":true}}", boardNow);
        check(unsettledJobs.process.equals("UNKNOWN"), "unsettled windows work is not idle");
        Board incompleteJobs = Board.read("{\"schemaVersion\":1,\"observedAt\":\"" + boardAt
                + "\",\"pipeline\":{\"status\":\"idle\",\"pipelines\":[]},\"windowsJobs\":{\"unsettled\":null,\"inFlight\":[],\"liveAvailable\":false,\"complete\":false}}", boardNow);
        check(incompleteJobs.process.equals("UNKNOWN"), "incomplete job evidence is not idle");
        Board quietJobs = Board.read("{\"schemaVersion\":1,\"observedAt\":\"" + boardAt
                + "\",\"pipeline\":{\"status\":\"idle\",\"pipelines\":[]},\"windowsJobs\":{\"unsettled\":0,\"inFlight\":[],\"liveAvailable\":true,\"complete\":true}}", boardNow);
        check(quietJobs.process.equals("IDLE"), "complete quiet jobs stay idle");
        String jobs = idleHead + "\"windowsJobs\":{\"liveAvailable\":true,\"complete\":true,";
        String freshJobs = jobs + "\"observationAgeSeconds\":0,\"inFlight\":[";
        String job = "{\"id\":\"job1\",\"ageSeconds\":59,\"timeoutSeconds\":30}";
        for (String row : new String[] {"null", "{}", job.replace("job1", "bad id"), job.replace("59", "61"),
                job.replace("59", "-1"), job.replace("59", "null"), job.replace("30", "-1"),
                job.replace("30", "\"30\""), job.replace("30", "601"), "{\"id\":\"job1\",\"ageSeconds\":0}"}) {
            Board invalidJob = Board.read(freshJobs + row + "]}}", boardNow);
            check(invalidJob.process.equals("UNKNOWN"), row + " gave " + invalidJob.process);
        }
        String flight = "\"inFlight\":[" + job + "]}}";
        for (String fields : new String[] {"", "\"observationAgeSeconds\":4,", "\"observationAgeSeconds\":-1,",
                "\"sampledAt\":" + (boardNow.getEpochSecond() - 4) + ",\"observationAgeSeconds\":0,",
                "\"sampledAt\":" + (boardNow.getEpochSecond() + 1) + ",",
                "\"observationAgeSeconds\":0,\"inFlightTruncated\":true,",
                "\"observationAgeSeconds\":0,\"availability\":{\"state\":\"unknown\"},"}) {
            check(Board.read(jobs + fields + flight, boardNow).process.equals("UNKNOWN"), "job evidence " + fields);
        }
        String currentJob = freshJobs + "null," + job + "]}}";
        Board working = Board.read(currentJob, boardNow);
        check(working.process.equals("RUNNING"), "one valid job suffices");
        check(DisplayedSample.expiresAt(working, boardNow.toEpochMilli()) == boardNow.toEpochMilli() + 1_001L,
                "job deadline includes grace period");
        check(Board.read(currentJob, boardNow.plusSeconds(1)).process.equals("RUNNING"), "job at grace boundary");
        check(Board.read(currentJob, boardNow.plusMillis(1_001)).process.equals("UNKNOWN"), "expired on arrival");
        check(DisplayedSample.present(working, boardNow.toEpochMilli() + 1_001L, "old", false).process.equals("UNKNOWN"),
                "job expires without another read");
        check(Board.read(currentJob.replace("\"complete\":true", "\"complete\":false"), boardNow)
                .process.equals("UNKNOWN"), "incomplete job list");
        check(Board.read(currentJob.replace("59", "1"), boardNow.plusMillis(3_001L)).process.equals("UNKNOWN"),
                "observation age includes delivery time");
        String sampled = jobs + "\"sampledAt\":" + (boardNow.getEpochSecond() - 3) + "," + flight;
        check(Board.read(sampled, boardNow).process.equals("RUNNING"), "journal fresh at three seconds");
        check(Board.read(sampled, boardNow.plusMillis(1)).process.equals("UNKNOWN"), "journal expires before job");
        Board generating = Board.read("{\"schemaVersion\":1,\"observedAt\":\"" + boardAt
                + "\",\"pipeline\":{\"status\":\"idle\",\"pipelines\":[]},\"models\":[{\"host\":\"mac\",\"loaded\":true,\"state\":\"generating\",\"ageSeconds\":0}],\"activityKnown\":true}", boardNow);
        check(generating.process.equals("RUNNING"), "fresh generating mac model is running");
        Board busy = Board.read("{\"schemaVersion\":1,\"observedAt\":\"" + boardAt
                + "\",\"pipeline\":{\"status\":\"idle\",\"pipelines\":[]},\"models\":[{\"host\":\"mac\",\"loaded\":true,\"state\":\"busy\",\"ageSeconds\":0}],\"activityKnown\":true}", boardNow);
        check(busy.process.equals("RUNNING"), "fresh busy mac model is running");
        Board unverified = Board.read("{\"schemaVersion\":1,\"observedAt\":\"" + boardAt
                + "\",\"pipeline\":{\"status\":\"idle\",\"pipelines\":[]},\"models\":[{\"host\":\"mac\",\"loaded\":true,\"state\":\"generating\",\"ageSeconds\":0}],\"activityKnown\":false}", boardNow);
        check(unverified.process.equals("UNKNOWN"), "unverified generating is unknown");
        Board staleModel = Board.read("{\"schemaVersion\":1,\"observedAt\":\"" + boardAt
                + "\",\"pipeline\":{\"status\":\"idle\",\"pipelines\":[]},\"models\":[{\"host\":\"mac\",\"loaded\":true,\"state\":\"busy\",\"ageSeconds\":31}],\"activityKnown\":true}", boardNow);
        check(staleModel.process.equals("UNKNOWN"), "stale busy model is unknown");
        Board missingAge = Board.read("{\"schemaVersion\":1,\"observedAt\":\"" + boardAt
                + "\",\"pipeline\":{\"status\":\"idle\",\"pipelines\":[]},\"models\":[{\"host\":\"mac\",\"loaded\":true,\"state\":\"generating\"}],\"activityKnown\":true}", boardNow);
        check(missingAge.process.equals("UNKNOWN"), "generating without age is unknown");
        Board unknownActivity = Board.read("{\"schemaVersion\":1,\"observedAt\":\"" + boardAt
                + "\",\"pipeline\":{\"status\":\"idle\",\"pipelines\":[]},\"models\":[{\"host\":\"mac\",\"loaded\":true,\"state\":\"idle\",\"ageSeconds\":0}],\"activityKnown\":false}", boardNow);
        check(unknownActivity.process.equals("UNKNOWN"), "activityKnown false is not idle");
        Board missingKnown = Board.read("{\"schemaVersion\":1,\"observedAt\":\"" + boardAt
                + "\",\"pipeline\":{\"status\":\"idle\",\"pipelines\":[]},\"models\":[{\"host\":\"mac\",\"loaded\":true,\"state\":\"generating\",\"ageSeconds\":0}]}", boardNow);
        check(missingKnown.process.equals("UNKNOWN"), "generating without activityKnown is unknown");
        Board bareIdle = Board.read("{\"schemaVersion\":1,\"observedAt\":\"" + boardAt
                + "\",\"pipeline\":{\"status\":\"idle\",\"pipelines\":[]}}", boardNow);
        check(bareIdle.process.equals("IDLE"), "no activityKnown and no models stays idle");
        String models = idleHead + "\"activityKnown\":true,\"models\":[";
        for (String row : new String[] {
                "{\"loaded\":true,\"state\":\"unknown\",\"ageSeconds\":0}",
                "{\"loaded\":true,\"state\":\"loaded\",\"ageSeconds\":0}",
                "{\"loaded\":true,\"state\":\"idle\",\"ageSeconds\":31}",
                "{\"loaded\":true,\"state\":\"idle\"}",
                "{\"state\":\"idle\",\"ageSeconds\":0}",
                "{\"loaded\":false,\"state\":\"busy\",\"ageSeconds\":0}"}) {
            Board uncertain = Board.read(models + row + "]}", boardNow);
            check(uncertain.process.equals("UNKNOWN"), row + " gave " + uncertain.process);
        }
        String idleModel = "{\"loaded\":true,\"state\":\"idle\",\"ageSeconds\":0}";
        check(Board.read(idleHead + "\"models\":[" + idleModel + "]}", boardNow).process.equals("UNKNOWN"),
                "idle model needs known activity");
        check(Board.read(models + idleModel + ",{\"loaded\":false,\"state\":\"unloaded\"}]}", boardNow)
                .process.equals("IDLE"), "fresh idle and unloaded models are quiet");
        Board chosen = Board.read("{\"schemaVersion\":1,\"observedAt\":\"" + boardAt
                + "\",\"pipeline\":{\"status\":\"running\",\"runId\":\"active\",\"pipelines\":[{\"runId\":\"waiting\",\"status\":\"waiting\",\"live\":true},{\"runId\":\"active\",\"status\":\"running\",\"live\":true}]}}", boardNow);
        check(chosen.process.equals("RUNNING") && chosen.runId.equals("active"), "pipeline run id wins over a newer waiting row");
        check(Face.attachment(false, chosen).equals("UNATTACHED  active"), "inner attach shows the running run id");
        Board runningRow = Board.read("{\"schemaVersion\":1,\"observedAt\":\"" + boardAt
                + "\",\"pipeline\":{\"status\":\"running\",\"pipelines\":[{\"runId\":\"waiting\",\"status\":\"waiting\",\"live\":true},{\"runId\":\"active\",\"status\":\"running\",\"live\":true}]}}", boardNow);
        check(runningRow.runId.equals("active"), "live running row is used when pipeline run id is absent");
        check(Face.widgetProcess(idle).equals("IDLE\n2026-11-06 20:00Z"), "widget idle is timestamped history");
        check(Face.widgetProcess(face).equals("RUNNING\n2026-11-06 20:00Z"), "widget running is timestamped history");
        check(Face.widgetProcess(Board.none("No address")).equals("UNKNOWN"), "widget unknown stays unknown");
        Board dayOld = Board.stored("IDLE", idle.lane, idle.attachment, idle.runId, idle.detail, idle.connect, "2026-11-05T20:00:00Z");
        check(!Face.widgetProcess(idle).equals(Face.widgetProcess(dayOld)), "widget time tells a day-old reading apart");
        check(Face.widgetProcess(dayOld).equals("IDLE\n2026-11-05 20:00Z"), "widget keeps the earlier date");
        System.out.println("android monitor-core: " + checks + " checks passed");
    }

    private static int checks;

    private static void check(boolean value, String name) {
        checks++;
        if (!value) throw new AssertionError(name);
    }
}
