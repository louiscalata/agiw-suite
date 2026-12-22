import Foundation
import Security

enum LaunchError: String, Error {
    case selection = "Missing or invalid AGIWMonitorServer build setting."
    case resources = "Application resources are missing."
    case python = "Python 3 is unavailable. Install Python 3, then reopen Inference Monitor."
    case script = "The bundled server.py is missing or invalid."
    case binary = "The bundled bin/agiw-monitor is missing or not a regular executable."
    case root = "Invalid observer root. Check pyproject.toml and bundle_nisi.py."
    case random = "Could not generate a private observer capability."
    case launch = "The selected observer process could not start."
    case pipe = "Could not deliver private observer input."
}

struct Capability: Sendable {
    private let value: String

    init() throws {
        var bytes = [UInt8](repeating: 0, count: 32)
        guard SecRandomCopyBytes(kSecRandomDefault, bytes.count, &bytes) == errSecSuccess else {
            throw LaunchError.random
        }
        value = bytes.map { String(format: "%02x", $0) }.joined()
    }

    // server.py: def read_native_capability(parent_pid, stream=None)
    func deliver(_ writer: FileHandle) throws {
        defer { try? writer.close() }
        guard fcntl(writer.fileDescriptor, F_SETNOSIGPIPE, 1) != -1 else { throw LaunchError.pipe }
        do { try writer.write(contentsOf: Data((value + "\n").utf8)) }
        catch { throw LaunchError.pipe }
    }

    func authorize(_ request: inout URLRequest) {
        request.setValue(value, forHTTPHeaderField: "X-AGIW-Control")
    }
}

// f2f1a658:Monitor.swift: enum MonitorPythonPolicy
enum MonitorPythonPolicy {
    static func chosenPath(isExecutable: (String) -> Bool, developerDirectory: () -> String?) -> String? {
        for path in ["/opt/homebrew/bin/python3", "/usr/local/bin/python3", "/usr/bin/python3"] {
            guard isExecutable(path) else { continue }
            if path == "/usr/bin/python3" {
                guard let directory = developerDirectory(), !directory.isEmpty else { return nil }
                let root = directory.hasSuffix("/") ? String(directory.dropLast()) : directory
                guard isExecutable(root + path) else { return nil }
            }
            return path
        }
        return nil
    }

    static func activeDeveloperDirectory() -> String? {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/xcode-select")
        process.arguments = ["-p"]
        let output = Pipe()
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        do { try process.run() } catch { return nil }
        process.waitUntilExit()
        guard process.terminationStatus == 0 else { return nil }
        let data = output.fileHandleForReading.readDataToEndOfFile()
        return String(data: data, encoding: .utf8)?.trimmingCharacters(in: .whitespacesAndNewlines)
    }
}

struct LaunchPlan {
    let resources: URL
    let executable: URL
    let arguments: [String]
    let environment: [String: String]

    // Monitor.swift: func launchObserver()
    init(choice: String?, resources: URL?, ceiling: UInt64?, parent: Int32 = getpid(),
         environment: [String: String] = ProcessInfo.processInfo.environment,
         regular: (URL) -> Bool = LaunchPlan.regular,
         executableFile: (String) -> Bool = FileManager.default.isExecutableFile(atPath:),
         developerDirectory: () -> String? = MonitorPythonPolicy.activeDeveloperDirectory,
         manifest: (URL) throws -> String = { try String(contentsOf: $0, encoding: .utf8) }) throws {
        guard let resources else { throw LaunchError.resources }
        self.resources = resources
        let args = ["--port", "0", "--parent-pid", String(parent)]
        switch choice {
        case "python":
            guard let python = MonitorPythonPolicy.chosenPath(isExecutable: executableFile,
                                                             developerDirectory: developerDirectory)
            else { throw LaunchError.python }
            let script = resources.appendingPathComponent("server.py")
            guard regular(script) else { throw LaunchError.script }
            executable = URL(fileURLWithPath: python)
            arguments = ["-I", "-B", "-u", script.path] + args
        case "rust":
            let binary = resources.appendingPathComponent("bin/agiw-monitor")
            guard regular(binary), executableFile(binary.path),
                  binary.resolvingSymlinksInPath() == resources.resolvingSymlinksInPath().appendingPathComponent("bin/agiw-monitor")
            else { throw LaunchError.binary }
            let project = resources.appendingPathComponent("pyproject.toml")
            guard regular(project), regular(resources.appendingPathComponent("bundle_nisi.py")),
                  let text = try? manifest(project), Self.validProject(text) else { throw LaunchError.root }
            executable = binary
            arguments = args
        default: throw LaunchError.selection
        }
        var env = environment.filter { !$0.key.hasPrefix("PYTHON") }
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        env["PATH"] = "/opt/homebrew/bin:/usr/local/bin:\(home)/.lmstudio/bin:/usr/bin:/bin:/usr/sbin:/sbin"
        env["PYTHONUNBUFFERED"] = "1"
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        env["AGIW_GPU_WORKING_SET_BYTES"] = ceiling.flatMap { $0 > 0 ? String($0) : nil }
        self.environment = env
    }

    private static func regular(_ url: URL) -> Bool {
        let file = try? url.resourceValues(forKeys: [.isRegularFileKey, .isSymbolicLinkKey])
        return file?.isRegularFile == true && file?.isSymbolicLink == false
    }

    // rust/agiw-orchestrator-mcp/src/checkout.rs: fn find_checkout(start: &Path)
    private static func validProject(_ text: String) -> Bool {
        var project = false
        for line in text.components(separatedBy: .newlines) {
            let field = line.trimmingCharacters(in: .whitespaces)
            if field.hasPrefix("[") { project = field == "[project]" }
            if project, field.range(of: #"^name\s*=\s*("agiw"|'agiw')\s*(#.*)?$"#,
                                    options: .regularExpression) != nil { return true }
        }
        return false
    }
}

@MainActor
final class ObserverProcess {
    enum Event: Sendable, Equatable { case stdout(Data), exited(Int32), bindFailed }
    typealias Receiver = @MainActor @Sendable (UInt64, Event) -> Void
    typealias Spawn = @MainActor (LaunchPlan, UInt64, @escaping Receiver) throws -> Handle

    struct Handle: Sendable {
        let pid: Int32
        let capability: Capability
        let stop: @Sendable () -> Void
    }

    struct InputFailure: Error {
        let child: Handle
    }

    static func start(_ plan: LaunchPlan, generation: UInt64, receive: @escaping Receiver) throws -> Handle {
        let child = try ObserverProcess()
        let writer = try child.launch(plan, generation: generation, receive: receive)
        let handle = Handle(pid: child.process.processIdentifier, capability: child.capability, stop: { child.stop() })
        do { try child.capability.deliver(writer) }
        catch { throw InputFailure(child: handle) }
        return handle
    }

    private let process = Process()
    private let output = Pipe()
    private let errors = Pipe()
    private var startup = StartupEvents()
    private let capability: Capability

    private init() throws { capability = try Capability() }

    // server.py: def main()
    private func launch(_ plan: LaunchPlan, generation: UInt64, receive: @escaping Receiver) throws -> FileHandle {
        let input = Pipe()
        process.executableURL = plan.executable
        process.arguments = plan.arguments
        process.currentDirectoryURL = plan.resources
        process.environment = plan.environment
        process.standardInput = input
        process.standardOutput = output
        process.standardError = errors
        process.terminationHandler = { [weak self] child in
            let status = child.terminationStatus
            DispatchQueue.main.async { [weak self] in
                if let event = self?.startup.exited(status) { receive(generation, event) }
            }
        }
        output.fileHandleForReading.readabilityHandler = { [weak self] handle in
            let data = handle.availableData
            if data.isEmpty { handle.readabilityHandler = nil }
            DispatchQueue.main.async { [weak self] in
                if let event = self?.startup.stdout(data) { receive(generation, event) }
            }
        }
        errors.fileHandleForReading.readabilityHandler = { [weak self] handle in
            let data = handle.availableData
            if data.isEmpty { handle.readabilityHandler = nil }
            DispatchQueue.main.async { [weak self] in
                if let event = self?.startup.stderr(data) { receive(generation, event) }
            }
        }
        do { try process.run() } catch {
            disconnect()
            throw LaunchError.launch
        }
        return input.fileHandleForWriting
    }

    nonisolated private func disconnect() {
        output.fileHandleForReading.readabilityHandler = nil
        errors.fileHandleForReading.readabilityHandler = nil
        process.terminationHandler = nil
    }

    // Monitor.swift: func applicationWillTerminate(_ notification: Notification)
    nonisolated private func stop() {
        disconnect()
        guard process.isRunning else { return }
        process.terminate()
        let deadline = ProcessInfo.processInfo.systemUptime + 1.5
        while process.isRunning && ProcessInfo.processInfo.systemUptime < deadline {
            Thread.sleep(forTimeInterval: 0.025)
        }
        if process.isRunning { kill(process.processIdentifier, SIGKILL) }
    }
}

// server.py: def main()
// rust/agiw-orchestrator-mcp/src/server/launch.rs: pub fn bind_error
struct StartupEvents {
    private static let prefix = Array("server.py: cannot bind to 127.0.0.1:".utf8)
    private var remaining = 2048
    private var matched = 0
    private var pending: ObserverProcess.Event?

    mutating func exited(_ status: Int32) -> ObserverProcess.Event? {
        guard remaining > 0 else { return .exited(status) }
        pending = .exited(status)
        return nil
    }

    mutating func stdout(_ data: Data) -> ObserverProcess.Event? {
        if data.isEmpty, remaining > 0 {
            if pending == nil { pending = .stdout(data) }
            return nil
        }
        remaining = 0
        return pending ?? .stdout(data)
    }

    mutating func stderr(_ data: Data) -> ObserverProcess.Event? {
        guard remaining > 0 else { return nil }
        for byte in data.prefix(remaining) {
            remaining -= 1
            if byte == 10 {
                matched = 0
            } else if matched >= 0, byte == Self.prefix[matched] {
                matched += 1
                if matched == Self.prefix.count {
                    remaining = 0
                    return .bindFailed
                }
            } else {
                matched = -1
            }
        }
        guard data.isEmpty || remaining == 0 else { return nil }
        remaining = 0
        return pending
    }
}
