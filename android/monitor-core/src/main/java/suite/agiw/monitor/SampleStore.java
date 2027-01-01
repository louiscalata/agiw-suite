package suite.agiw.monitor;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.LinkedHashMap;
import java.util.Map;

/** The last reading the person made. The widget does not contact an observer. */
public final class SampleStore {
    private SampleStore() {}

    public static void write(Path file, Board board, long nowMillis) throws IOException {
        String[] keys = {"process", "lane", "attachment", "runId", "detail", "connect", "observed"};
        String[] values = {board.process, board.lane, board.attachment, board.runId, board.detail, board.connect, board.observed};
        // Version 2 means the values are escaped.
        boolean escaped = false;
        for (String value : values) escaped |= needsEscape(value);
        StringBuilder text = new StringBuilder()
                .append("version=").append(escaped ? "2" : "1").append('\n')
                .append("savedAt=").append(nowMillis).append('\n');
        for (int i = 0; i < keys.length; i++) text.append(line(keys[i], values[i], escaped));
        if (board.freshForMillis != Board.SAMPLE_MILLIS) {
            text.append("freshForMillis=").append(board.freshForMillis).append('\n');
        }
        Files.write(file, text.toString().getBytes(StandardCharsets.UTF_8));
    }

    public static Board present(Path file, long nowMillis) {
        Map<String, String> fields;
        try {
            fields = read(file);
        } catch (IOException ex) {
            return Board.none("No sample yet");
        }
        String version = fields.get("version");
        if (!"1".equals(version) && !"2".equals(version)) return Board.none("No sample yet");
        long savedAt;
        long freshFor;
        try {
            savedAt = Long.parseLong(fields.getOrDefault("savedAt", ""));
            freshFor = Long.parseLong(fields.getOrDefault("freshForMillis", Long.toString(Board.SAMPLE_MILLIS)));
        } catch (NumberFormatException ex) {
            return Board.none("No sample yet");
        }
        Board stored = Board.stored(
                fields.getOrDefault("process", "UNKNOWN"),
                fields.getOrDefault("lane", "NOT MEASURED"),
                fields.getOrDefault("attachment", "NO RUN"),
                fields.getOrDefault("runId", "not reported"),
                fields.getOrDefault("detail", ""),
                fields.getOrDefault("connect", "NONE"),
                fields.getOrDefault("observed", "not reported"), freshFor);
        return present(stored, savedAt, nowMillis);
    }

    static Board present(Board stored, long savedAtMillis, long nowMillis) {
        boolean savedExpired = nowMillis < savedAtMillis || nowMillis - savedAtMillis > 30_000L;
        return DisplayedSample.present(stored, nowMillis, "Last sample is old. This widget did not read again.", savedExpired);
    }

    private static Map<String, String> read(Path file) throws IOException {
        Map<String, String> fields = new LinkedHashMap<>();
        for (String row : new String(Files.readAllBytes(file), StandardCharsets.UTF_8).split("\n")) {
            int cut = row.indexOf('=');
            if (cut <= 0) continue;
            fields.put(row.substring(0, cut), row.substring(cut + 1));
        }
        // Version 1 stored backslashes as they were, so only its old rule applies.
        boolean escaped = "2".equals(fields.get("version"));
        fields.replaceAll((key, value) -> escaped ? unescape(value) : value.replace("\\n", "\n"));
        return fields;
    }

    private static boolean needsEscape(String value) {
        return value != null && (value.contains("\\n") || value.indexOf('\n') >= 0 || value.indexOf('\r') >= 0);
    }

    private static String unescape(String value) {
        StringBuilder out = new StringBuilder();
        for (int i = 0; i < value.length(); i++) {
            char c = value.charAt(i);
            if (c != '\\' || i + 1 == value.length()) {
                out.append(c);
                continue;
            }
            char next = value.charAt(++i);
            switch (next) {
                case '\\' -> out.append('\\');
                case 'n' -> out.append('\n');
                case 'r' -> out.append('\r');
                default -> out.append('\\').append(next);
            }
        }
        return out.toString();
    }

    private static String line(String key, String value, boolean escaped) {
        String safe = value == null ? "" : value;
        if (escaped) safe = safe.replace("\\", "\\\\").replace("\n", "\\n").replace("\r", "\\r");
        return key + "=" + safe + "\n";
    }
}
