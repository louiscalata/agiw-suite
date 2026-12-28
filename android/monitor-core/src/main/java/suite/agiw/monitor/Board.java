package suite.agiw.monitor;

import java.time.Instant;
import java.util.List;
import java.util.Map;

/** Read-only view of one observer payload. Missing fields stay unknown. */
public final class Board {
    public final String process;
    public final String lane;
    public final String attachment;
    public final String runId;
    public final String detail;
    public final String acceptance;
    public final String connect;
    public final String observed;

    private Board(String process, String lane, String attachment, String runId, String detail, String connect, String observed) {
        this.process = process;
        this.lane = lane;
        this.attachment = attachment;
        this.runId = runId;
        this.detail = detail;
        this.acceptance = Acceptance.LINE;
        this.connect = connect;
        this.observed = observed;
    }

    public static Board stored(String process, String lane, String attachment, String runId, String detail, String connect, String observed) {
        return new Board(process, lane, attachment, runId, detail, connect, observed);
    }

    public Board aged(String process, String detail) {
        return new Board(process, lane, attachment, runId, detail, connect, observed);
    }

    public static Board none(String detail) {
        return new Board("UNKNOWN", "NOT MEASURED", "NO RUN", "not reported", detail, "NONE", "not reported");
    }

    public static Board refused(String detail) {
        return new Board("UNKNOWN", "NOT MEASURED", "NO RUN", "not reported", detail, "REFUSED", "not reported");
    }

    public static Board disconnected(String detail) {
        return new Board("UNKNOWN", "NOT MEASURED", "NO RUN", "not reported", detail, "DISCONNECTED", "not reported");
    }

    /** A refusal stays REFUSED. Anything else that is not a sample stays DISCONNECTED. */
    public static Board from(ObserverClient.Result result, Instant now) {
        if (result == null) return none("No address");
        String detail = result.detail() == null ? "" : result.detail();
        if (refusedDetail(detail)) return refused(detail);
        if (!result.ok()) return disconnected(detail.isEmpty() ? "Observer did not answer" : detail);
        return read(result.body(), now == null ? Instant.EPOCH : now);
    }

    private static boolean refusedDetail(String detail) {
        return "Cleartext is not used".equals(detail)
                || "No address".equals(detail)
                || "Type an https address".equals(detail)
                || "Address was not read".equals(detail)
                || "Address has credentials".equals(detail)
                || "Address has no host".equals(detail);
    }

    public static Board read(String json, Instant now) {
        Object parsed;
        try {
            parsed = Json.parse(json);
        } catch (RuntimeException ex) {
            return none("Payload was not read");
        }
        if (!(parsed instanceof Map<?, ?> root)) return none("Payload was not an object");
        Object version = root.get("schemaVersion");
        if (!(version instanceof Long) || ((Long) version).longValue() != 1L) return none("Schema was not 1");
        String observedText = root.get("observedAt") instanceof String text ? text : "";
        Instant observed = instant(observedText);
        if (observed == null) return none("Observation time was not reported");
        long nowMillis;
        long age;
        try {
            nowMillis = now.toEpochMilli();
            age = Math.subtractExact(nowMillis, observed.toEpochMilli());
        } catch (ArithmeticException ex) {
            return none("Observation time is out of range");
        }
        boolean live = liveRoute(root) || liveJob(root) || liveModel(root);
        boolean blocked = needsAction(root);
        boolean unsettled = !live && !blocked && !quiet(root);
        Overview.Word word = Overview.word(true, true, false, false, live, blocked, unsettled);
        Hold hold = attachment(root);
        Board sample = new Board(word.name(), lane(root), hold.word, hold.runId, word.name(), "SAMPLE", observedText);
        return DisplayedSample.present(sample, nowMillis,
                "Sample is " + (age / 1000L) + "s from the clock used by this client. Stale is not idle and not unknown.", false);
    }

    private static boolean liveRoute(Map<?, ?> root) {
        Object pipeline = root.get("pipeline");
        if (!(pipeline instanceof Map<?, ?> pipe)) return false;
        Object rows = pipe.get("pipelines");
        if (!(rows instanceof List<?> list)) return false;
        for (Object row : list) {
            if (!(row instanceof Map<?, ?> item)) continue;
            if (Boolean.TRUE.equals(item.get("live")) && "running".equals(item.get("status"))) return true;
        }
        return false;
    }

    private static boolean liveJob(Map<?, ?> root) {
        Object jobs = root.get("windowsJobs");
        if (!(jobs instanceof Map<?, ?> map)) return false;
        if (!Boolean.TRUE.equals(map.get("liveAvailable"))) return false;
        Object rows = map.get("inFlight");
        return rows instanceof List<?> list && !list.isEmpty();
    }

    /** Fresh, verified busy or generating activity. Unknown activity is not live. */
    private static boolean liveModel(Map<?, ?> root) {
        if (!Boolean.TRUE.equals(root.get("activityKnown"))) return false;
        Object models = root.get("models");
        if (!(models instanceof List<?> list)) return false;
        for (Object row : list) {
            if (!(row instanceof Map<?, ?> item)) continue;
            if (!Boolean.TRUE.equals(item.get("loaded"))) continue;
            Object state = item.get("state");
            if (!"generating".equals(state) && !"busy".equals(state)) continue;
            if (!freshAge(item.get("ageSeconds"))) continue;
            return true;
        }
        return false;
    }

    private static boolean freshAge(Object value) {
        double age;
        if (value instanceof Long number) age = number.doubleValue();
        else if (value instanceof Double number) age = number.doubleValue();
        else return false;
        return age >= 0.0 && age <= 30.0 && !Double.isNaN(age);
    }

    private static boolean needsAction(Map<?, ?> root) {
        Object rows = root.get("components");
        if (!(rows instanceof List<?> list)) return false;
        for (Object row : list) {
            if (!(row instanceof Map<?, ?> item)) continue;
            if ("nisi".equals(item.get("id")) && "needs-action".equals(item.get("state"))) return true;
        }
        return false;
    }

    private static boolean quiet(Map<?, ?> root) {
        Object pipeline = root.get("pipeline");
        if (!(pipeline instanceof Map<?, ?> pipe)) return false;
        if (!"idle".equals(pipe.get("status"))) return false;
        if (needsAction(root)) return false;
        Object rows = pipe.get("pipelines");
        if (!(rows instanceof List<?> list)) return false;
        for (Object row : list) {
            if (!(row instanceof Map<?, ?> item)) return false;
            if (!"idle".equals(item.get("status"))) return false;
            if (Boolean.TRUE.equals(item.get("live"))) return false;
        }
        return jobsQuiet(root) && modelsQuiet(root);
    }

    /**
     * Idle needs quiet models. Unverified generating or busy, or
     * activityKnown false, is unknown. No activityKnown and no models
     * keeps the earlier idle answer.
     */
    private static boolean modelsQuiet(Map<?, ?> root) {
        if (Boolean.FALSE.equals(root.get("activityKnown"))) return false;
        Object models = root.get("models");
        if (models == null) return true;
        if (!(models instanceof List<?> list)) return false;
        boolean known = Boolean.TRUE.equals(root.get("activityKnown"));
        for (Object row : list) {
            if (!(row instanceof Map<?, ?> item)) return false;
            Object state = item.get("state");
            if (!"generating".equals(state) && !"busy".equals(state)) continue;
            if (!known) return false;
            if (!Boolean.TRUE.equals(item.get("loaded"))) return false;
            if (!freshAge(item.get("ageSeconds"))) return false;
        }
        return true;
    }

    /**
     * When job data is present, quiet needs a complete available reading and
     * zero unsettled jobs. A missing journal count is unknown, not idle.
     */
    private static boolean jobsQuiet(Map<?, ?> root) {
        if (!root.containsKey("windowsJobs")) return true;
        Object jobs = root.get("windowsJobs");
        if (!(jobs instanceof Map<?, ?> map)) return false;
        if (!Boolean.TRUE.equals(map.get("complete"))) return false;
        if (!Boolean.TRUE.equals(map.get("liveAvailable"))) return false;
        Object unsettled = map.get("unsettled");
        if (!(unsettled instanceof Long count) || count.longValue() != 0L) return false;
        Object rows = map.get("inFlight");
        return rows instanceof List<?> list && list.isEmpty();
    }

    // Both lanes are read before a word is chosen. A healthy fast lane must not hide a deep mismatch.
    private static String lane(Map<?, ?> root) {
        boolean mismatch = false;
        boolean upWithoutServed = false;
        boolean named = false;
        Object worker = root.get("windowsWorker");
        if (worker instanceof Map<?, ?> map) {
            Object lanes = map.get("lanes");
            if (lanes instanceof Map<?, ?> laneMap) {
                for (String name : new String[] {"fast", "deep"}) {
                    Object lane = laneMap.get(name);
                    if (!(lane instanceof Map<?, ?> one)) continue;
                    String expected = text(one.get("model"));
                    String served = text(one.get("servedModel"));
                    if (expected != null || served != null) named = true;
                    if (expected != null && served != null && !expected.equals(served)) mismatch = true;
                    if (Boolean.TRUE.equals(one.get("up")) && served == null) upWithoutServed = true;
                }
            }
        }
        Object models = root.get("models");
        if (models instanceof List<?> list && !list.isEmpty()) named = true;
        if (mismatch) return "MISMATCH";
        if (upWithoutServed) return "NOT READY";
        if (named) return "INVENTORY";
        return "NOT MEASURED";
    }

    private static Hold attachment(Map<?, ?> root) {
        String runId = null;
        Object pipeline = root.get("pipeline");
        if (pipeline instanceof Map<?, ?> pipe) {
            runId = text(pipe.get("runId"));
            if (runId == null) {
                Object rows = pipe.get("pipelines");
                if (rows instanceof List<?> list) {
                    String first = null;
                    for (Object row : list) {
                        if (!(row instanceof Map<?, ?> item)) continue;
                        String id = text(item.get("runId"));
                        if (id == null) continue;
                        if (first == null) first = id;
                        if (Boolean.TRUE.equals(item.get("live")) && "running".equals(item.get("status"))) {
                            runId = id;
                            break;
                        }
                    }
                    if (runId == null) runId = first;
                }
            }
        }
        if (runId == null) return new Hold("NO RUN", "not reported");
        return new Hold("UNATTACHED", runId);
    }

    private static String text(Object value) {
        return value instanceof String s && !s.isBlank() ? s : null;
    }

    private static Instant instant(Object value) {
        if (!(value instanceof String text) || text.isBlank()) return null;
        try {
            return Instant.parse(text);
        } catch (RuntimeException ex) {
            return null;
        }
    }

    private record Hold(String word, String runId) {}
}
