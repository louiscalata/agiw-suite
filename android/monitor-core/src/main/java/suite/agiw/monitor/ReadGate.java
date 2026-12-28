package suite.agiw.monitor;

/** One read at a time. An older reply must not replace a newer one. */
public final class ReadGate {
    private int generation;
    private String address = "";
    private Board cleared = Board.none("No address");

    public synchronized int begin() {
        return begin(address);
    }

    public synchronized int begin(String next) {
        address = normalize(next);
        cleared = Board.none("No address");
        return ++generation;
    }

    public synchronized void cancel() {
        generation++;
    }

    public synchronized boolean accepts(int token) {
        return token > 0 && token == generation;
    }

    public synchronized boolean accepts(int token, String next) {
        return accepts(token) && normalize(next).equals(address);
    }

    /** Drop the in-flight token and the sample that belonged to the old address. */
    public synchronized void addressChanged(String next) {
        String value = normalize(next);
        if (value.equals(address)) return;
        address = value;
        generation++;
        cleared = Board.none(value.isEmpty() ? "No address" : "Address changed");
    }

    public synchronized Board cleared() {
        return cleared;
    }

    public static boolean changed(String previous, String next) {
        return !normalize(previous).equals(normalize(next));
    }

    private static String normalize(String value) {
        return value == null ? "" : value.trim();
    }
}
