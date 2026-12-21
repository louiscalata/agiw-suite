import Foundation
import Security

enum LaunchError: String, Error {
    case selection = "Missing or invalid AGIWMonitorServer build setting."
    case resources = "Application resources are missing."
    case python = "Python 3 at /opt/homebrew/bin/python3 is unavailable."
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
         manifest: (URL) throws -> String = { try String(contentsOf: $0, encoding: .utf8) }) throws {
        guard let resources else { throw LaunchError.resources }
        self.resources = resources
        let args = ["--port", "0", "--parent-pid", String(parent)]
        switch choice {
        case "python":
            let python = "/opt/homebrew/bin/python3"
            guard executableFile(python) else { throw LaunchError.python }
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
    enum Event: Sendable { case stdout(Data), exited(Int32), bindFailed }
    typealias Receiver = @MainActor @Sendable (UInt64, Event) -> Void
    typealias Spawn = @MainActor (LaunchPlan, UInt64, @escaping Receiver) throws -> Handle

    struct Handle {
        let pid: Int32
        let capability: Capability
        let stop: @MainActor () -> Void
    }

    static func start(_ plan: LaunchPlan, generation: UInt64, receive: @escaping Receiver) throws -> Handle {
        let child = try ObserverProcess()
        do {
            try child.launch(plan, generation: generation, receive: receive)
            return Handle(pid: child.process.processIdentifier, capability: child.capability, stop: child.stop)
        } catch {
            child.stop()
            throw error
        }
    }

    private let process = Process()
    private let output = Pipe()
    private let errors = Pipe()
    private var bindPrefix = ArraySlice("server.py: cannot bind to 127.0.0.1:".utf8)
    private let capability: Capability

    private init() throws { capability = try Capability() }

    // server.py: def main()
    private func launch(_ plan: LaunchPlan, generation: UInt64, receive: @escaping Receiver) throws {
        let input = Pipe()
        process.executableURL = plan.executable
        process.arguments = plan.arguments
        process.currentDirectoryURL = plan.resources
        process.environment = plan.environment
        process.standardInput = input
        process.standardOutput = output
        process.standardError = errors
        process.terminationHandler = { child in
            let status = child.terminationStatus
            DispatchQueue.main.async { receive(generation, .exited(status)) }
        }
        output.fileHandleForReading.readabilityHandler = { handle in
            let data = handle.availableData
            if data.isEmpty { handle.readabilityHandler = nil }
            DispatchQueue.main.async { receive(generation, .stdout(data)) }
        }
        errors.fileHandleForReading.readabilityHandler = { [weak self] handle in
            let data = handle.availableData
            if data.isEmpty { handle.readabilityHandler = nil }
            DispatchQueue.main.async { [weak self] in
                guard let self, !self.bindPrefix.isEmpty else { return }
                let length = min(self.bindPrefix.count, data.count)
                guard data.prefix(length).elementsEqual(self.bindPrefix.prefix(length)) else {
                    self.bindPrefix.removeAll()
                    return
                }
                self.bindPrefix.removeFirst(length)
                if self.bindPrefix.isEmpty { receive(generation, .bindFailed) }
            }
        }
        do { try process.run() } catch { throw LaunchError.launch }
        try capability.deliver(input.fileHandleForWriting)
    }

    // Monitor.swift: func applicationWillTerminate(_ notification: Notification)
    private func stop() {
        output.fileHandleForReading.readabilityHandler = nil
        errors.fileHandleForReading.readabilityHandler = nil
        process.terminationHandler = nil
        guard process.isRunning else { return }
        process.terminate()
        let deadline = ProcessInfo.processInfo.systemUptime + 1.5
        while process.isRunning && ProcessInfo.processInfo.systemUptime < deadline {
            Thread.sleep(forTimeInterval: 0.025)
        }
        if process.isRunning { kill(process.processIdentifier, SIGKILL) }
    }
}
