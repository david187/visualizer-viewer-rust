import Foundation
import Network

/// TCP listener the desktop reaches through usbmuxd port forwarding.
/// On connect: send capability JSON (length-prefixed, see docs/protocol.md),
/// then read length-prefixed control messages. Video frames will be sent
/// on the same connection once Encoder is implemented.
final class Listener: ObservableObject {
    static let port: UInt16 = 7331

    @Published var statusText = "listener: not started"
    @Published var log: [String] = []

    weak var camera: CameraManager?
    private var listener: NWListener?
    private var connection: NWConnection?

    func start() {
        do {
            let params = NWParameters.tcp
            listener = try NWListener(using: params, on: NWEndpoint.Port(rawValue: Self.port)!)
        } catch {
            statusText = "listener: failed \(error)"
            return
        }
        listener?.newConnectionHandler = { [weak self] conn in
            DispatchQueue.main.async { self?.accept(conn) }
        }
        listener?.stateUpdateHandler = { [weak self] state in
            DispatchQueue.main.async {
                switch state {
                case .ready:
                    self?.statusText = "listener: ready on port \(Self.port), waiting for USB desktop"
                case .failed(let err):
                    self?.statusText = "listener: failed \(err)"
                default:
                    break
                }
            }
        }
        listener?.start(queue: .global(qos: .userInitiated))
    }

    private func accept(_ conn: NWConnection) {
        connection?.cancel()
        connection = conn
        conn.stateUpdateHandler = { [weak self] state in
            DispatchQueue.main.async {
                switch state {
                case .ready:
                    self?.statusText = "desktop connected"
                    self?.sendCapabilities()
                    self?.receiveLoop()
                case .failed, .cancelled:
                    self?.statusText = "listener: ready on port \(Self.port), waiting for USB desktop"
                default:
                    break
                }
            }
        }
        conn.start(queue: .global(qos: .userInitiated))
    }

    // MARK: - Framing: u32 little-endian length + payload (docs/protocol.md)

    private func sendFramed(_ payload: Data) {
        var header = UInt32(payload.count).littleEndian
        var data = Data(bytes: &header, count: 4)
        data.append(payload)
        connection?.send(content: data, completion: .contentProcessed { _ in })
    }

    private func sendCapabilities() {
        guard let camera,
              let json = try? JSONSerialization.data(withJSONObject: camera.capabilities())
        else { return }
        sendFramed(json)
        appendLog("sent capabilities (\(json.count) bytes)")
    }

    private func receiveLoop() {
        // Read 4-byte length, then that many bytes of JSON control message.
        connection?.receive(minimumIncompleteLength: 4, maximumLength: 4) { [weak self] data, _, _, error in
            guard let self, error == nil, let data, data.count == 4 else { return }
            let length = data.withUnsafeBytes { $0.load(as: UInt32.self).littleEndian }
            guard length > 0, length < 1_000_000 else { return }
            self.connection?.receive(minimumIncompleteLength: Int(length),
                                     maximumLength: Int(length)) { [weak self] body, _, _, _ in
                if let body { self?.handleControl(body) }
                self?.receiveLoop()
            }
        }
    }

    private func handleControl(_ body: Data) {
        guard let obj = try? JSONSerialization.jsonObject(with: body) as? [String: Any],
              let type = obj["type"] as? String
        else {
            appendLog("control: unparseable message")
            return
        }
        appendLog("control: \(type) \(obj)")
        DispatchQueue.main.async { [weak self] in
            guard let camera = self?.camera else { return }
            switch type {
            case "zoom":
                if let v = obj["factor"] as? Double { camera.setZoom(CGFloat(v)) }
            case "focus":
                if let x = obj["x"] as? Double, let y = obj["y"] as? Double {
                    camera.focus(at: CGPoint(x: x, y: y))
                }
            case "torch":
                if let on = obj["on"] as? Bool { camera.setTorch(on) }
            case "lens":
                if let id = obj["id"] as? String { camera.switchLens(id: id) }
            default:
                break // unknown control: ignore (forward compatible)
            }
        }
    }

    private func appendLog(_ line: String) {
        DispatchQueue.main.async { [weak self] in
            self?.log.append(line)
            if let count = self?.log.count, count > 20 {
                self?.log.removeFirst(count - 20)
            }
        }
    }
}
