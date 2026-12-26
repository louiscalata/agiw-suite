import Foundation

enum Route: String, Sendable, CaseIterable {
    case snapshot = "/api/snapshot"
    case suite = "/api/suite"
    case components = "/api/components"
    case jev = "/api/components/jev"
    case tuning = "/api/eci-tuning"
    case jobs = "/api/eci-jobs"
    case readiness = "/api/online-code-mode/readiness"
    case model = "/api/models/control"
    case autoUnload = "/api/models/auto-unload"
    case repair = "/api/eci-tuning/repair"
    case headless = "/api/online-code-mode/headless"
    case nisiCheck = "/api/components/nisi/check"
    case jevCheck = "/api/components/jev/check"
}

struct Reply: Sendable {
    let status: Int
    let data: Data
}

enum LinkError: String, Error {
    case origin = "The reply came from a different observer address."
    case generation = "The reply belongs to a different observer generation."
    case redirect = "The observer tried to redirect the request."
    case oversized = "The observer reply exceeded the size limit."
    case malformed = "The observer returned an invalid reply."
    case invalidRequest = "Invalid observer request."
    case timeout = "The observer did not answer before the deadline."
    case unavailable = "Could not reach the local observer."
}

private final class RefuseRedirects: NSObject, URLSessionTaskDelegate {
    let generation: UInt64

    init(generation: UInt64) { self.generation = generation }

    func urlSession(_ session: URLSession, task: URLSessionTask,
                    willPerformHTTPRedirection response: HTTPURLResponse, newRequest request: URLRequest,
                    completionHandler: @escaping @Sendable (URLRequest?) -> Void) {
        completionHandler(nil)
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didReceive challenge: URLAuthenticationChallenge,
                    completionHandler: @escaping @Sendable (URLSession.AuthChallengeDisposition, URLCredential?) -> Void) {
        completionHandler(.cancelAuthenticationChallenge, nil)
    }

    func urlSession(_ session: URLSession, task: URLSessionTask,
                    needNewBodyStream completionHandler: @escaping @Sendable (InputStream?) -> Void) {
        completionHandler(nil)
    }
}

struct ObserverClient: Sendable {
    typealias Transport = @Sendable (URLRequest, UInt64) async throws -> (URLResponse, Data, UInt64)
    private static func limit(for request: URLRequest) -> Int {
        request.url?.path == Route.tuning.rawValue ? 4_194_304 : 2_000_000
    }
    let generation: UInt64
    private let authority: String
    private let capability: Capability
    private let send: Transport

    init(port: UInt16, generation: UInt64, capability: Capability,
         send: @escaping Transport = { try await transfer($0, generation: $1) }) throws {
        guard port > 0, port != 1235 else { throw LinkError.origin }
        self.authority = "127.0.0.1:\(port)"
        self.generation = generation
        self.capability = capability
        self.send = send
    }

    // server.py: def do_POST(self)
    func request(_ route: Route, body: Data? = nil) throws -> URLRequest {
        let origin = "http://" + authority
        guard let url = URL(string: origin + route.rawValue) else { throw LinkError.origin }
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData,
                                 timeoutInterval: route == .snapshot ? 1 : (route == .suite ? 10 : 5))
        request.setValue(authority, forHTTPHeaderField: "Host")
        request.setValue("close", forHTTPHeaderField: "Connection")
        request.setValue("identity", forHTTPHeaderField: "Accept-Encoding")
        if let body {
            guard [.model, .autoUnload, .repair, .headless, .nisiCheck, .jevCheck].contains(route),
                  (2...1024).contains(body.count) else { throw LinkError.invalidRequest }
            request.httpMethod = "POST"
            request.httpBody = body
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.setValue(String(body.count), forHTTPHeaderField: "Content-Length")
            request.setValue(origin, forHTTPHeaderField: "Origin")
            capability.authorize(&request)
        } else if route == .nisiCheck || route == .jevCheck {
            throw LinkError.invalidRequest
        }
        return request
    }

    func read(_ route: Route, body: Data? = nil) async throws -> Reply {
        let request = try request(route, body: body)
        do {
            try Task.checkCancellation()
            let (response, data, id) = try await send(request, generation)
            guard generation == id else { throw LinkError.generation }
            let status = try Self.validate(response, for: request)
            guard data.count < Self.limit(for: request) else { throw LinkError.oversized }
            guard response.expectedContentLength < 0 || response.expectedContentLength == data.count else {
                throw LinkError.malformed
            }
            if (200...299).contains(status) || status == 503 {
                guard (try? JSONSerialization.jsonObject(with: data)) is [String: Any] else {
                    throw LinkError.malformed
                }
            }
            return Reply(status: status, data: data)
        } catch let error as LinkError {
            throw error
        } catch URLError.timedOut {
            throw LinkError.timeout
        } catch {
            throw LinkError.unavailable
        }
    }

    // server.py: def reply(self, status, payload, mime)
    private static func validate(_ response: URLResponse, for request: URLRequest) throws -> Int {
        guard let http = response as? HTTPURLResponse else { throw LinkError.malformed }
        guard http.url == request.url else { throw LinkError.origin }
        guard !(300...399).contains(http.statusCode) else { throw LinkError.redirect }
        guard http.expectedContentLength < limit(for: request) else { throw LinkError.oversized }
        if (200...299).contains(http.statusCode) || http.statusCode == 503 {
            guard http.mimeType == "application/json" else { throw LinkError.malformed }
        }
        return http.statusCode
    }

    static func transfer(_ request: URLRequest, generation: UInt64) async throws -> (URLResponse, Data, UInt64) {
        let config = URLSessionConfiguration.ephemeral
        config.urlCache = nil
        config.httpCookieStorage = nil
        config.httpShouldSetCookies = false
        config.urlCredentialStorage = nil
        config.connectionProxyDictionary = [:]
        config.timeoutIntervalForResource = request.timeoutInterval
        let delegate = RefuseRedirects(generation: generation)
        let session = URLSession(configuration: config, delegate: delegate, delegateQueue: nil)
        defer { session.invalidateAndCancel() }
        let (stream, response) = try await session.bytes(for: request)
        _ = try validate(response, for: request)
        let limit = limit(for: request)
        var data = Data()
        for try await byte in stream {
            guard data.count < limit - 1 else { throw LinkError.oversized }
            data.append(byte)
        }
        return (response, data, delegate.generation)
    }
}
