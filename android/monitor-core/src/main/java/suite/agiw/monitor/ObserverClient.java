package suite.agiw.monitor;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.net.HttpURLConnection;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.util.function.Supplier;
import javax.net.ssl.HttpsURLConnection;
import javax.net.ssl.SSLContext;

/** HTTPS only. Cleartext is refused before a socket is opened. */
public final class ObserverClient {
    private final SSLContext ssl;
    private final Object gate = new Object();
    private HttpURLConnection active;
    private int epoch;

    public ObserverClient() {
        this(null);
    }

    /** Test builds pass a context that trusts only their fixture certificate. */
    public ObserverClient(SSLContext ssl) {
        this.ssl = ssl;
    }

    /** Mark the read cancelled now. Close the socket off this thread. */
    public void cancel() {
        HttpURLConnection connection;
        synchronized (gate) {
            epoch++;
            connection = active;
            active = null;
        }
        if (connection == null) return;
        try {
            Thread closer = new Thread(() -> disconnectQuietly(connection), "agiw-disconnect");
            closer.setDaemon(true);
            closer.start();
        } catch (RuntimeException ignored) {
            // The reader still closes the connection in its own finally.
        }
    }

    private static void disconnectQuietly(HttpURLConnection connection) {
        try {
            connection.disconnect();
        } catch (Exception ignored) {
        }
    }

    public Result getSnapshot(URI base, int timeoutMs) {
        return prepareSnapshot(base, timeoutMs).get();
    }

    /** Capture cancellation state before queuing the worker. */
    public Supplier<Result> prepareSnapshot(URI base, int timeoutMs) {
        synchronized (gate) {
            int start = epoch;
            return () -> getSnapshot(base, timeoutMs, start);
        }
    }

    private Result getSnapshot(URI base, int timeoutMs, int start) {
        if (base == null) return Result.refused("No address");
        if (base.getScheme() == null) return Result.refused("Type an https address");
        if (!"https".equalsIgnoreCase(base.getScheme())) return Result.refused("Cleartext is not used");
        if (base.getUserInfo() != null) return Result.refused("Address has credentials");
        String host = bracketedHost(base.getHost());
        if (host == null || host.isBlank() || "[]".equals(host)) return Result.refused("Address has no host");
        int port = base.getPort();
        URI target;
        try {
            target = URI.create(base.getScheme() + "://" + host + (port >= 0 ? ":" + port : "") + "/api/snapshot");
        } catch (IllegalArgumentException ex) {
            return Result.refused("Address was not read");
        }
        long deadline = System.nanoTime() + Math.max(timeoutMs, 0) * 1_000_000L;
        HttpURLConnection previous;
        synchronized (gate) {
            if (start != epoch) return new Result(false, 0, "", "Observer did not answer");
            previous = active;
            active = null;
        }
        if (previous != null) previous.disconnect();
        HttpURLConnection connection = null;
        try {
            if (remainingMs(deadline) <= 0 || cancelled(start)) {
                return new Result(false, 0, "", "Observer did not answer");
            }
            connection = (HttpURLConnection) target.toURL().openConnection();
            synchronized (gate) {
                if (start != epoch) {
                    connection.disconnect();
                    return new Result(false, 0, "", "Observer did not answer");
                }
                active = connection;
            }
            if (connection instanceof HttpsURLConnection https && ssl != null) https.setSSLSocketFactory(ssl.getSocketFactory());
            if (!applyRemaining(connection, deadline) || cancelled(start)) {
                return new Result(false, 0, "", "Observer did not answer");
            }
            connection.setInstanceFollowRedirects(false);
            connection.setRequestMethod("GET");
            int status = connection.getResponseCode();
            if (cancelled(start) || remainingMs(deadline) <= 0) {
                return new Result(false, 0, "", "Observer did not answer");
            }
            InputStream stream = status >= 400 ? connection.getErrorStream() : connection.getInputStream();
            String body = readLimited(stream, connection, deadline, start);
            if (status == 404 || status == 410) return new Result(false, status, "", "Endpoint was not found");
            if (status != 200) return new Result(false, status, "", "HTTP " + status);
            if (body == null) return new Result(false, status, "", "Payload was not read");
            return new Result(true, status, body, "");
        } catch (Exception ex) {
            return new Result(false, 0, "", "Observer did not answer");
        } finally {
            synchronized (gate) {
                if (active == connection) active = null;
            }
            if (connection != null) connection.disconnect();
        }
    }

    /** IPv6 hosts from URI.getHost() have no brackets. The snapshot URI needs them. */
    static String bracketedHost(String host) {
        if (host == null) return null;
        if (host.indexOf(':') >= 0 && !host.startsWith("[")) return "[" + host + "]";
        return host;
    }

    private boolean cancelled(int start) {
        synchronized (gate) {
            return start != epoch;
        }
    }

    private static boolean applyRemaining(HttpURLConnection connection, long deadline) {
        int remain = remainingMs(deadline);
        if (remain <= 0) return false;
        connection.setConnectTimeout(remain);
        connection.setReadTimeout(remain);
        return true;
    }

    private static int remainingMs(long deadline) {
        long left = deadline - System.nanoTime();
        if (left <= 0L) return 0;
        long ms = (left + 999_999L) / 1_000_000L;
        if (ms > Integer.MAX_VALUE) return Integer.MAX_VALUE;
        return (int) ms;
    }

    /** Null means the body was larger than the cap. The caller does not keep it. */
    private String readLimited(InputStream stream, HttpURLConnection connection, long deadline, int start) throws IOException {
        if (stream == null) return "";
        byte[] buf = new byte[8192];
        int total = 0;
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        int read;
        while (true) {
            if (cancelled(start) || !applyRemaining(connection, deadline)) throw new IOException("deadline");
            read = stream.read(buf);
            if (read < 0) break;
            if (total + read > 1_000_000) return null;
            out.write(buf, 0, read);
            total += read;
        }
        if (cancelled(start) || remainingMs(deadline) <= 0) throw new IOException("deadline");
        return new String(out.toByteArray(), StandardCharsets.UTF_8);
    }

    public record Result(boolean ok, int status, String body, String detail) {
        static Result refused(String detail) {
            return new Result(false, 0, "", detail);
        }
    }
}
