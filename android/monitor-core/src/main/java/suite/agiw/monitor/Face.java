package suite.agiw.monitor;

import java.time.Instant;
import java.time.ZoneOffset;
import java.time.format.DateTimeFormatter;

/**
 * Words for one board on the tall window or the short window.
 * The short window prefixes LANE, ATTACH, and CONNECT. The stored board
 * keeps the fields, so a later tall window does not repeat those prefixes
 * and does not drop the run id.
 */
public final class Face {
    private static final DateTimeFormatter WIDGET_TIME =
            DateTimeFormatter.ofPattern("uuuu-MM-dd HH:mm'Z'").withZone(ZoneOffset.UTC);
    private Face() {}

    public static String lane(boolean cover, Board board) {
        return cover ? "LANE  " + board.lane : board.lane;
    }

    public static String attachment(boolean cover, Board board) {
        return cover ? "ATTACH  " + board.attachment : board.attachment + "  " + board.runId;
    }

    public static String connect(boolean cover, Board board) {
        return cover ? "CONNECT  " + board.connect : board.connect;
    }

    /**
     * Widget text is a stored reading. Idle and running keep the observation
     * date and minute on a second line so a deferred refresh cannot look live
     * and a day-old reading stays distinct at the smallest widget size.
     */
    public static String widgetProcess(Board board) {
        if (board == null) return "UNKNOWN";
        if ("SAMPLE".equals(board.connect)
                && ("IDLE".equals(board.process) || "RUNNING".equals(board.process))
                && board.observed != null
                && !board.observed.isBlank()
                && !"not reported".equals(board.observed)) {
            return board.process + "\n" + widgetTime(board.observed);
        }
        return board.process;
    }

    private static String widgetTime(String observed) {
        try {
            return WIDGET_TIME.format(Instant.parse(observed));
        } catch (RuntimeException ex) {
            return observed;
        }
    }
}
