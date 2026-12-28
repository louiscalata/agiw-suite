package suite.agiw.monitor;

import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.InetSocketAddress;
import java.net.URI;
import java.net.URL;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.KeyStore;
import java.time.Instant;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.Executors;
import java.util.function.Supplier;
import javax.net.ssl.KeyManagerFactory;
import javax.net.ssl.SSLContext;
import javax.net.ssl.TrustManagerFactory;
import com.sun.net.httpserver.HttpsConfigurator;
import com.sun.net.httpserver.HttpsServer;

public final class ClientTest {
    private static void delayedRead() throws Exception {
        ObserverClient client = new ObserverClient();
        URI old = URI.create("https://old.invalid");
        Supplier<ObserverClient.Result> delayed = client.prepareSnapshot(old, 0);
        client.cancel();

        // Stand in for the replacement while it is waiting for a response.
        HttpURLConnection replacement = new HttpURLConnection(new URL("https://new.invalid")) {
            public void connect() {}
            public boolean usingProxy() { return false; }
            public void disconnect() { throw new AssertionError("old read disconnected replacement"); }
        };
        var active = ObserverClient.class.getDeclaredField("active");
        active.setAccessible(true);
        active.set(client, replacement);
        check(!delayed.get().ok(), "cancelled read cannot return a sample");
        check(active.get(client) == replacement, "replacement is still active");
    }

    public static void main(String[] args) throws Exception {
        delayedRead();
        if (args.length > 0 && args[0].equals("delayed")) {
            System.out.println("android delayed read: " + checks + " checks passed");
            return;
        }
        ReadGate gate = new ReadGate();
        int first = gate.begin();
        int second = gate.begin();
        check(!gate.accepts(first), "older reply dropped");
        check(gate.accepts(second), "newer reply kept");
        gate.cancel();
        check(!gate.accepts(second), "cancelled reply dropped");
        check(!gate.accepts(0), "zero token");
        ReadGate bound = new ReadGate();
        int hostA = bound.begin("https://a.example/");
        check(bound.accepts(hostA, "https://a.example/"), "reply matches the address that started the read");
        bound.addressChanged("https://b.example/");
        check(!bound.accepts(hostA, "https://a.example/"), "address change drops the earlier reply");
        check(!bound.accepts(hostA, "https://b.example/"), "address change does not keep the old token");
        check(bound.cleared().process.equals("UNKNOWN") && bound.cleared().detail.equals("Address changed"),
                "address change clears the displayed sample");
        int hostB = bound.begin("https://b.example/");
        check(bound.accepts(hostB, "https://b.example/"), "a new read binds the new address");
        check(!ReadGate.changed("https://b.example/", " https://b.example/ "), "trim does not count as a change");
        check(ReadGate.changed("https://b.example/", "https://c.example/"), "a different host is a change");

        ObserverClient client = new ObserverClient();
        ObserverClient.Result clear = client.getSnapshot(URI.create("http://127.0.0.1:9/api/snapshot"), 500);
        check(!clear.ok() && clear.detail().equals("Cleartext is not used"), "cleartext");
        Board clearBoard = Board.from(clear, Instant.now());
        check(clearBoard.connect.equals("REFUSED") && clearBoard.acceptance.contains("ROLLBACK OPEN"), "cleartext stays refused");
        ObserverClient.Result bare = client.getSnapshot(URI.create("example.com"), 500);
        check(!bare.ok() && bare.detail().equals("Type an https address"), "bare host");
        check(Board.from(bare, Instant.now()).connect.equals("REFUSED"), "bare host is refused");
        check(Board.from(null, Instant.now()).detail.equals("No address"), "null result");
        ObserverClient.Result v6 = client.getSnapshot(URI.create("https://[::1]:9/"), 800);
        check(!v6.ok() && v6.detail().equals("Observer did not answer"), "ipv6 unreachable " + v6.detail());
        check(ObserverClient.bracketedHost("::1").equals("[::1]"), "ipv6 host is bracketed");
        check(ObserverClient.bracketedHost("127.0.0.1").equals("127.0.0.1"), "ipv4 host is unchanged");
        ObserverClient.Result upper = client.getSnapshot(URI.create("HTTP://127.0.0.1:9/api/snapshot"), 500);
        check(!upper.ok() && upper.detail().equals("Cleartext is not used"), "uppercase cleartext");
        ObserverClient.Result file = client.getSnapshot(URI.create("file:///etc/passwd"), 500);
        check(!file.ok() && file.detail().equals("Cleartext is not used"), "file uri");
        ObserverClient.Result opaque = client.getSnapshot(URI.create("https:example.com"), 500);
        check(!opaque.ok() && opaque.detail().equals("Address has no host"), "https without a host");
        ObserverClient.Result secret = client.getSnapshot(URI.create("https://user:secret@127.0.0.1/api/snapshot"), 500);
        check(!secret.ok() && secret.detail().equals("Address has credentials"), "typed credentials");
        check(!secret.detail().contains("secret"), "refusal does not echo the secret");

        Fixture fixture = Fixture.start();
        try {
            ObserverClient.Result untrusted = new ObserverClient().getSnapshot(fixture.base, 2000);
            check(!untrusted.ok(), "platform trust rejects the fixture cert");
            ObserverClient trusted = new ObserverClient(fixture.trust);
            fixture.body = "{\"schemaVersion\":1,\"observedAt\":\"" + Instant.now()
                    + "\",\"pipeline\":{\"status\":\"idle\",\"pipelines\":[]}}";
            ObserverClient.Result ok = trusted.getSnapshot(fixture.base, 2000);
            Board quiet = Board.read(ok.body(), Instant.now());
            check(ok.ok(), "https ok " + ok.detail());
            check(quiet.process.equals("IDLE"), "fresh idle " + quiet.process);
            check(quiet.lane.equals("NOT MEASURED"), "no lane");
            check(quiet.attachment.equals("NO RUN"), "no run");
            check(quiet.connect.equals("SAMPLE"), "sample");
            check(quiet.acceptance.contains("ROLLBACK OPEN"), "rollback");

            String old = Instant.now().minusSeconds(90).toString();
            fixture.body = payload(old, "idle", false);
            Board stale = Board.read(trusted.getSnapshot(fixture.base, 2000).body(), Instant.now());
            check(stale.process.equals("STALE"), "stale " + stale.process);
            check(stale.observed.equals(old), "time kept " + stale.observed);
            check(!stale.process.equals("UNKNOWN"), "stale is not unknown");

            fixture.body = payload(Instant.now().toString(), "running", true);
            Board live = Board.read(trusted.getSnapshot(fixture.base, 2000).body(), Instant.now());
            check(live.process.equals("RUNNING"), "running");
            check(live.runId.equals("run-1"), "run id");
            check(live.attachment.equals("UNATTACHED"), "unattached");

            fixture.body = "{\"schemaVersion\":1}";
            Board missingTime = Board.read(trusted.getSnapshot(fixture.base, 2000).body(), Instant.now());
            check(missingTime.process.equals("UNKNOWN"), "missing time");

            ObserverClient.Result down = trusted.getSnapshot(URI.create("https://127.0.0.1:9/"), 500);
            check(!down.ok() && down.detail().equals("Observer did not answer"), "down " + down.detail());
            Board downBoard = Board.from(down, Instant.now());
            check(downBoard.connect.equals("DISCONNECTED") && downBoard.process.equals("UNKNOWN"), "unreachable stays unknown");
            check(downBoard.acceptance.contains("ROLLBACK OPEN"), "unreachable keeps the acceptance line");
            check(Board.from(new ObserverClient.Result(false, 500, "", "HTTP 500"), Instant.now()).connect.equals("DISCONNECTED"), "http 500 is disconnected");
            Board blocked = Board.read(blockedPayload(Instant.now().toString()), Instant.now());
            check(blocked.process.equals("BLOCKED"), "blocked " + blocked.process);
            String mismatch = "{\"schemaVersion\":1,\"observedAt\":\"" + Instant.now()
                    + "\",\"pipeline\":{\"status\":\"idle\",\"pipelines\":[]},\"windowsWorker\":{\"lanes\":{\"fast\":{\"model\":\"a\",\"servedModel\":\"b\",\"up\":true}}}}";
            Board lane = Board.read(mismatch, Instant.now());
            check(lane.lane.equals("MISMATCH"), "mismatch " + lane.lane);
            check(lane.process.equals("IDLE"), "inventory is not live " + lane.process);
            String deepMismatch = "{\"schemaVersion\":1,\"observedAt\":\"" + Instant.now()
                    + "\",\"pipeline\":{\"status\":\"idle\",\"pipelines\":[]},\"windowsWorker\":{\"lanes\":{"
                    + "\"fast\":{\"model\":\"same\",\"servedModel\":\"same\",\"up\":true},"
                    + "\"deep\":{\"model\":\"a\",\"servedModel\":\"b\",\"up\":true}}}}";
            check(Board.read(deepMismatch, Instant.now()).lane.equals("MISMATCH"), "deep mismatch is visible");
            String deepNotReady = "{\"schemaVersion\":1,\"observedAt\":\"" + Instant.now()
                    + "\",\"pipeline\":{\"status\":\"idle\",\"pipelines\":[]},\"windowsWorker\":{\"lanes\":{"
                    + "\"fast\":{\"model\":\"same\",\"servedModel\":\"same\"},"
                    + "\"deep\":{\"up\":true}}}}";
            check(Board.read(deepNotReady, Instant.now()).lane.equals("NOT READY"), "deep not-ready outranks a fast name");
            String namedOnly = "{\"schemaVersion\":1,\"observedAt\":\"" + Instant.now()
                    + "\",\"pipeline\":{\"status\":\"idle\",\"pipelines\":[]},\"windowsWorker\":{\"lanes\":{"
                    + "\"fast\":{\"model\":\"same\",\"servedModel\":\"same\"}}}}";
            check(Board.read(namedOnly, Instant.now()).lane.equals("INVENTORY"), "a name without activity stays inventory");
            check(Board.read("", Instant.now()).process.equals("UNKNOWN"), "empty");
            check(Board.read("{}", Instant.now()).process.equals("UNKNOWN"), "object");
            check(Board.read("[]", Instant.now()).process.equals("UNKNOWN"), "array");
            check(Board.read("null", Instant.now()).process.equals("UNKNOWN"), "null");
            Object exponent = Json.parse("{\"small\":1e-05,\"large\":2E+3}");
            check(((Number) ((java.util.Map<?, ?>) exponent).get("small")).doubleValue() == 1.0e-5, "exponent float");
            check(((Number) ((java.util.Map<?, ?>) exponent).get("large")).doubleValue() == 2000.0, "signed exponent");
            List<?> exponentArray = (List<?>) Json.parse("[1e-05,-2E+3]");
            check(((Number) exponentArray.get(0)).doubleValue() == 1.0e-5, "array exponent");
            check(((Number) exponentArray.get(1)).doubleValue() == -2000.0, "negative array exponent");
            for (String malformed : List.of("1e", "1e+", "1e-", "1efoo", "1.e2", ".1e2", "-.1e2")) {
                try { Json.parse(malformed); throw new AssertionError("accepted malformed number: " + malformed); }
                catch (IllegalArgumentException expected) { check(true, "reject " + malformed); }
            }
            try { Json.parse("1e309"); throw new AssertionError("accepted overflowing number"); }
            catch (IllegalArgumentException expected) { check(true, "reject exponent overflow"); }
            Json.parse("[".repeat(64) + "0" + "]".repeat(64));
            check(true, "64 nested containers accepted");
            try { Json.parse("[".repeat(65) + "0" + "]".repeat(65)); throw new AssertionError("deep nesting accepted"); }
            catch (IllegalArgumentException expected) { check(true, "65 nested containers rejected"); }
            Json.parse("{\"x\":".repeat(64) + "0" + "}".repeat(64));
            check(true, "64 nested objects accepted");
            try { Json.parse("{\"x\":".repeat(65) + "0" + "}".repeat(65)); throw new AssertionError("deep objects accepted"); }
            catch (IllegalArgumentException expected) { check(true, "65 nested objects rejected"); }
            String deep = "[".repeat(100_000);
            try { Json.parse(deep); throw new AssertionError("deep nesting accepted"); }
            catch (IllegalArgumentException expected) { check(true, "deep nesting rejected"); }
            String fresh = Instant.now().toString();
            Board partial = Board.read("{\"schemaVersion\":1,\"observedAt\":\"" + fresh
                    + "\",\"pipeline\":{\"status\":\"idle\"}}", Instant.now());
            check(partial.process.equals("UNKNOWN"), "partial idle " + partial.process);
            Board quietList = Board.read("{\"schemaVersion\":1,\"observedAt\":\"" + fresh
                    + "\",\"pipeline\":{\"status\":\"idle\",\"pipelines\":[]}}", Instant.now());
            check(quietList.process.equals("IDLE"), "explicit idle " + quietList.process);
            Board both = Board.read("{\"schemaVersion\":1,\"observedAt\":\"" + fresh
                    + "\",\"pipeline\":{\"status\":\"idle\",\"pipelines\":[{\"runId\":\"run-1\",\"status\":\"running\",\"live\":true}]},"
                    + "\"components\":[{\"id\":\"nisi\",\"state\":\"needs-action\"}]}", Instant.now());
            check(both.process.equals("RUNNING"), "live beats blocked " + both.process);

            fixture.body = "{";
            ObserverClient.Result malformed = trusted.getSnapshot(fixture.base, 2000);
            check(malformed.ok(), "malformed transport");
            check(Board.read(malformed.body(), Instant.now()).process.equals("UNKNOWN"), "malformed is unknown");

            fixture.body = "{\"schemaVersion\":1,\"observedAt\":\"" + Instant.now()
                    + "\",\"pipeline\":{\"status\":\"idle\"}}";
            Board partialFetch = Board.read(trusted.getSnapshot(fixture.base, 2000).body(), Instant.now());
            check(partialFetch.process.equals("UNKNOWN"), "partial fetch " + partialFetch.process);

            fixture.mode = "missing";
            ObserverClient.Result missing = trusted.getSnapshot(fixture.base, 2000);
            check(!missing.ok() && missing.status() == 404 && missing.detail().equals("Endpoint was not found"), "missing endpoint " + missing.detail());
            Board missingBoard = Board.from(missing, Instant.now());
            check(missingBoard.connect.equals("DISCONNECTED") && missingBoard.process.equals("UNKNOWN"), "missing endpoint is not a sample");
            check(missingBoard.acceptance.contains("ROLLBACK OPEN"), "missing endpoint keeps acceptance");

            fixture.mode = "huge";
            ObserverClient.Result huge = trusted.getSnapshot(fixture.base, 2000);
            check(!huge.ok() && huge.detail().equals("Payload was not read"), "huge payload " + huge.detail());
            check(Board.from(huge, Instant.now()).connect.equals("DISCONNECTED"), "huge payload is disconnected");

            fixture.mode = "redirect";
            ObserverClient.Result redirect = trusted.getSnapshot(fixture.base, 2000);
            check(!redirect.ok() && redirect.status() == 302, "redirect is not followed " + redirect.detail());
            check(!redirect.detail().contains("http://"), "redirect target is not fetched");

            fixture.mode = "drop";
            ObserverClient.Result dropped = trusted.getSnapshot(fixture.base, 1500);
            check(!dropped.ok() && dropped.body().isEmpty(), "fixture disconnect " + dropped.detail());
            check(!dropped.detail().equals("Cleartext is not used"), "disconnect is not a policy refusal");

            fixture.mode = "slow";
            fixture.delayMs = 2000;
            ObserverClient delayed = new ObserverClient(fixture.trust);
            long slowStarted = System.nanoTime();
            ObserverClient.Result slow = delayed.getSnapshot(fixture.base, 400);
            long slowMs = (System.nanoTime() - slowStarted) / 1_000_000L;
            check(!slow.ok() && slow.detail().equals("Observer did not answer"), "slow observer misses the deadline " + slow.detail());
            check(slowMs < 1500L, "whole request ends near the deadline " + slowMs);

            fixture.mode = "drip";
            fixture.delayMs = 150;
            fixture.body = "{\"schemaVersion\":1,\"observedAt\":\"" + Instant.now()
                    + "\",\"pipeline\":{\"status\":\"idle\",\"pipelines\":[]}}";
            long dripStarted = System.nanoTime();
            ObserverClient.Result drip = delayed.getSnapshot(fixture.base, 400);
            long dripMs = (System.nanoTime() - dripStarted) / 1_000_000L;
            check(!drip.ok(), "dripped body misses the whole-request deadline " + drip.detail());
            check(dripMs < 1500L, "drip does not reset the deadline on each read " + dripMs);

            fixture.mode = "slow";
            fixture.delayMs = 2500;
            ObserverClient cancellable = new ObserverClient(fixture.trust);
            final ObserverClient.Result[] cancelled = new ObserverClient.Result[1];
            Thread reader = new Thread(() -> cancelled[0] = cancellable.getSnapshot(fixture.base, 4000), "agiw-cancel");
            long cancelStarted = System.nanoTime();
            reader.start();
            Thread.sleep(120L);
            long callStarted = System.nanoTime();
            cancellable.cancel();
            long callMs = (System.nanoTime() - callStarted) / 1_000_000L;
            reader.join(1500L);
            long cancelMs = (System.nanoTime() - cancelStarted) / 1_000_000L;
            check(callMs < 200L, "cancel returns before disconnect finishes " + callMs);
            check(!reader.isAlive(), "cancel stops the active read");
            check(cancelled[0] != null && !cancelled[0].ok(), "cancelled read is not a sample");
            check(cancelMs < 1500L, "cancel does not wait out the slow observer " + cancelMs);
            try {
                cancellable.cancel();
            } catch (RuntimeException ex) {
                throw new AssertionError("cancel does not throw", ex);
            }
            fixture.mode = "body";
            fixture.delayMs = 0;
            fixture.body = "{\"schemaVersion\":1,\"observedAt\":\"" + Instant.now()
                    + "\",\"pipeline\":{\"status\":\"idle\",\"pipelines\":[]}}";
            check(cancellable.getSnapshot(fixture.base, 2000).ok(), "a later read works after cancel");

            Fixture wrongHost = Fixture.start(false);
            try {
                ObserverClient named = new ObserverClient(wrongHost.trust);
                ObserverClient.Result host = named.getSnapshot(wrongHost.base, 2000);
                check(!host.ok(), "trusted certificate still checks the host");
            } finally {
                wrongHost.server.stop(0);
            }
        } finally {
            fixture.server.stop(0);
        }
        System.out.println("android client: " + checks + " checks passed");
    }

    private static String payload(String observed, String status, boolean live) {
        return "{\"schemaVersion\":1,\"observedAt\":\"" + observed + "\",\"pipeline\":{\"status\":\""
                + status + "\",\"pipelines\":[{\"runId\":\"run-1\",\"status\":\""
                + (live ? "running" : "idle") + "\",\"live\":" + live + "}]}}";
    }

    private static String blockedPayload(String observed) {
        return "{\"schemaVersion\":1,\"observedAt\":\"" + observed
                + "\",\"pipeline\":{\"status\":\"idle\",\"pipelines\":[]},\"components\":[{\"id\":\"nisi\",\"state\":\"needs-action\"}]}";
    }

    private static int checks;

    private static void check(boolean value, String name) {
        checks++;
        if (!value) throw new AssertionError(name);
    }

    private static final class Fixture {
        HttpsServer server;
        URI base;
        SSLContext trust;
        volatile String body = "{}";
        volatile String mode = "body";
        volatile int delayMs;

        static Fixture start() throws Exception {
            return start(true);
        }

        static Fixture start(boolean san) throws Exception {
            Path dir = Files.createTempDirectory("agiw-tls");
            Path store = dir.resolve("test.p12");
            List<String> command = new ArrayList<>();
            command.add("keytool");
            command.add("-genkeypair");
            command.add("-alias");
            command.add("t");
            command.add("-keyalg");
            command.add("RSA");
            command.add("-keysize");
            command.add("2048");
            command.add("-storetype");
            command.add("PKCS12");
            command.add("-keystore");
            command.add(store.toString());
            command.add("-storepass");
            command.add("changeit");
            command.add("-keypass");
            command.add("changeit");
            command.add("-dname");
            command.add(san ? "CN=localhost" : "CN=example.invalid");
            command.add("-validity");
            command.add("1");
            if (san) {
                command.add("-ext");
                command.add("SAN=dns:localhost,ip:127.0.0.1");
            }
            Process tool = new ProcessBuilder(command).redirectErrorStream(true).start();
            String log = new String(tool.getInputStream().readAllBytes());
            if (tool.waitFor() != 0) throw new IllegalStateException(log);
            KeyStore keys = KeyStore.getInstance("PKCS12");
            try (var in = Files.newInputStream(store)) { keys.load(in, "changeit".toCharArray()); }
            KeyManagerFactory keysFactory = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm());
            keysFactory.init(keys, "changeit".toCharArray());
            SSLContext serverContext = SSLContext.getInstance("TLS");
            serverContext.init(keysFactory.getKeyManagers(), null, null);
            TrustManagerFactory trustFactory = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm());
            trustFactory.init(keys);
            SSLContext trust = SSLContext.getInstance("TLS");
            trust.init(null, trustFactory.getTrustManagers(), null);
            Fixture fixture = new Fixture();
            fixture.trust = trust;
            HttpsServer server = HttpsServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
            server.setHttpsConfigurator(new HttpsConfigurator(serverContext));
            server.setExecutor(Executors.newCachedThreadPool());
            server.createContext("/api/snapshot", exchange -> {
                if ("drop".equals(fixture.mode)) {
                    exchange.close();
                    return;
                }
                if ("missing".equals(fixture.mode)) {
                    exchange.sendResponseHeaders(404, -1);
                    exchange.close();
                    return;
                }
                if ("huge".equals(fixture.mode)) {
                    byte[] bytes = new byte[1_000_001];
                    exchange.sendResponseHeaders(200, bytes.length);
                    try (OutputStream out = exchange.getResponseBody()) { out.write(bytes); }
                    return;
                }
                if ("redirect".equals(fixture.mode)) {
                    exchange.getResponseHeaders().set("Location", "http://127.0.0.1/api/snapshot");
                    exchange.sendResponseHeaders(302, -1);
                    exchange.close();
                    return;
                }
                if ("slow".equals(fixture.mode)) {
                    try {
                        Thread.sleep(Math.max(0, fixture.delayMs));
                    } catch (InterruptedException ex) {
                        Thread.currentThread().interrupt();
                    }
                }
                byte[] bytes = fixture.body.getBytes(java.nio.charset.StandardCharsets.UTF_8);
                exchange.getResponseHeaders().set("Content-Type", "application/json");
                exchange.sendResponseHeaders(200, bytes.length);
                try (OutputStream out = exchange.getResponseBody()) {
                    if ("drip".equals(fixture.mode)) {
                        for (byte value : bytes) {
                            out.write(value);
                            out.flush();
                            try {
                                Thread.sleep(Math.max(0, fixture.delayMs));
                            } catch (InterruptedException ex) {
                                Thread.currentThread().interrupt();
                                return;
                            }
                        }
                    } else {
                        out.write(bytes);
                    }
                }
            });
            server.start();
            fixture.server = server;
            fixture.base = URI.create("https://127.0.0.1:" + server.getAddress().getPort());
            return fixture;
        }
    }
}
