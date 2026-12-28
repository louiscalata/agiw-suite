import Foundation

@main
struct HTTPTests {
    actor Recorder {
        var sent: [URLRequest] = []
        func record(_ request: URLRequest) { sent.append(request) }
    }

    private static let body = Data(#"{"enabled":true}"#.utf8)

    private static func response(_ url: URL?, status: Int, length: String? = nil) throws -> HTTPURLResponse {
        var fields = ["Content-Type": "application/json"]
        fields["Content-Length"] = length
        guard let url, let response = HTTPURLResponse(url: url, statusCode: status,
                httpVersion: "HTTP/1.0", headerFields: fields) else { throw LinkError.malformed }
        return response
    }

    static func main() async throws {
        let secret = try Capability()
        let pipe = Pipe()
        try secret.deliver(pipe.fileHandleForWriting)
        let line = String(decoding: pipe.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
        expect(line.range(of: #"\A[0-9a-f]{64}\n\z"#, options: .regularExpression) != nil, "one private input line")
        let recorder = Recorder()
        let client = try ObserverClient(port: 54321, generation: 7, capability: secret) { request, id in
            expect(id == 7, "request tagged")
            await recorder.record(request)
            throw URLError(.timedOut)
        }
        for route in Route.allCases where route != .nisiCheck && route != .jevCheck {
            let get = try client.request(route)
            expect(get.url?.absoluteString == "http://127.0.0.1:54321" + route.rawValue, "exact GET origin")
            expect(get.httpMethod == "GET" && get.httpBody == nil, "read only")
            expect(get.value(forHTTPHeaderField: "X-AGIW-Control") == nil, "GET has no capability")
        }
        expect(try client.request(.suite).timeoutInterval > 7.1, "allow the full Suite collection window")
        expect(try client.request(.snapshot).timeoutInterval == 1, "retain snapshot timeout")
        do {
            _ = try await client.read(.autoUnload, body: body)
            expect(false, "timeout must not settle")
        } catch { expect(error as? LinkError == .timeout, "timeout sanitized") }
        let requests = await recorder.sent
        expect(requests.count == 1, "POST never replayed")
        guard let post = requests.first else { throw LinkError.invalidRequest }
        expect(post.httpMethod == "POST" && post.httpBody == body, "exact posted bytes")
        let fields = ["X-AGIW-Control": String(line.dropLast()), "Host": "127.0.0.1:54321",
                      "Origin": "http://127.0.0.1:54321", "Content-Type": "application/json",
                      "Content-Length": String(body.count)]
        for (key, value) in fields { expect(post.value(forHTTPHeaderField: key) == value, "header \(key)") }
        expect(post.url?.absoluteString == "http://127.0.0.1:54321/api/models/auto-unload", "no secret in URL")
        expect(post.value(forHTTPHeaderField: "Transfer-Encoding") == nil, "fixed length")
        for count in [0, 1, 1025] {
            expect((try? client.request(.model, body: Data(count: count))) == nil, "body length rejected")
        }
        expect((try? client.request(.snapshot, body: body)) == nil, "read route rejects POST")
        expect((try? client.request(.jevCheck)) == nil, "check rejects GET")
        for port: UInt16 in [0, 1235] {
            expect((try? ObserverClient(port: port, generation: 1, capability: secret)) == nil, "disallowed port")
        }
        for status in [301, 302, 303, 307, 308] {
            let blocked = Recorder()
            let isolated = try ObserverClient(port: 54321, generation: 9, capability: secret) { request, _ in
                await blocked.record(request)
                return (try response(request.url, status: status), Data(), 9)
            }
            do {
                _ = try await isolated.read(.autoUnload, body: body)
                expect(false, "redirected POST accepted")
            } catch { expect(error as? LinkError == .redirect, "redirect refused") }
            expect(await blocked.sent.count == 1, "no POST replay on redirect")
        }
        let late = try ObserverClient(port: 54321, generation: 9, capability: secret) { request, _ in
            (try response(request.url, status: 200), Data("{}".utf8), 8)
        }
        expect((try? await late.read(.snapshot)) == nil, "old HTTP generation refused")
        try await reject(.redirect, status: 307)
        try await reject(.origin, origin: "http://127.0.0.1:54322/api/snapshot")
        try await reject(.origin, origin: "http://localhost:54321/api/snapshot")
        try await reject(.oversized, length: "2000000")
        try await reject(.oversized, data: Data(count: 2_000_000))
        try await reject(.malformed, length: "41")
        try await reject(.malformed, data: Data("[]".utf8))
        try await reject(.malformed, data: Data("{".utf8))
        let valid = try ObserverClient(port: 54321, generation: 1, capability: secret) { request, _ in
            (try response(request.url, status: 503), Data(#"{"status":"starting"}"#.utf8), 1)
        }
        expect(try await valid.read(.snapshot).status == 503, "starting body available")
    }

    private static func reject(_ expected: LinkError, status: Int = 200, origin: String? = nil,
                               length: String? = nil, data: Data = Data("{}".utf8)) async throws {
        let client = try ObserverClient(port: 54321, generation: 7, capability: Capability()) { request, _ in
            let url = origin.flatMap(URL.init(string:)) ?? request.url
            return (try response(url, status: status, length: length), data, 7)
        }
        do {
            _ = try await client.read(.snapshot)
            expect(false, "malformed response accepted")
        } catch { expect(error as? LinkError == expected, "reply rejected for \(expected)") }
    }
}
