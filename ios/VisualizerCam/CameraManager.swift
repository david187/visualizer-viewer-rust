import AVFoundation
import UIKit

/// Owns the AVCaptureSession. Skeleton: back camera preview + capability
/// reporting. Frame capture for encoding hooks in via
/// AVCaptureVideoDataOutput (TODO, see Encoder.swift).
final class CameraManager: NSObject, ObservableObject {
    let session = AVCaptureSession()
    @Published var statusText = "camera: not started"

    private(set) var device: AVCaptureDevice?

    func start() {
        switch AVCaptureDevice.authorizationStatus(for: .video) {
        case .authorized:
            configure()
        case .notDetermined:
            AVCaptureDevice.requestAccess(for: .video) { [weak self] granted in
                DispatchQueue.main.async {
                    if granted { self?.configure() }
                    else { self?.statusText = "camera: permission denied" }
                }
            }
        default:
            statusText = "camera: permission denied (Settings > Privacy > Camera)"
        }
    }

    private func configure() {
        session.beginConfiguration()
        session.sessionPreset = .hd1920x1080
        guard let device = AVCaptureDevice.default(
            .builtInWideAngleCamera, for: .video, position: .back),
              let input = try? AVCaptureDeviceInput(device: device),
              session.canAddInput(input)
        else {
            statusText = "camera: no back camera found"
            session.commitConfiguration()
            return
        }
        session.addInput(input)
        self.device = device
        // TODO: add AVCaptureVideoDataOutput, feed sample buffers to Encoder.
        session.commitConfiguration()
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            self?.session.startRunning()
        }
        statusText = "camera: \(device.localizedName) 1920x1080"
    }

    /// Capability dictionary sent to the desktop on connect (docs/protocol.md).
    func capabilities() -> [String: Any] {
        var lenses: [[String: Any]] = []
        let discovery = AVCaptureDevice.DiscoverySession(
            deviceTypes: [.builtInWideAngleCamera, .builtInUltraWideCamera,
                          .builtInTelephotoCamera],
            mediaType: .video, position: .unspecified)
        for d in discovery.devices {
            lenses.append([
                "id": d.uniqueID,
                "name": d.localizedName,
                "position": d.position == .front ? "front" : "back",
                "maxZoom": Double(d.activeFormat.videoMaxZoomFactor),
                "hasTorch": d.hasTorch,
                "hasFocus": d.isFocusModeSupported(.continuousAutoFocus),
            ])
        }
        return [
            "type": "capabilities",
            "protocol": 1,
            "deviceModel": UIDevice.current.model,
            "systemVersion": UIDevice.current.systemVersion,
            "lenses": lenses,
            "codecs": ["hevc", "h264"],
            "maxWidth": 1920,
            "maxHeight": 1080,
            "maxFps": 30,
        ]
    }

    // MARK: - Control stubs (wired from Listener; real impl next phase)

    func setZoom(_ factor: CGFloat) {
        // TODO: lockForConfiguration + videoZoomFactor (clamp to format max).
        print("control stub: zoom \(factor)")
    }

    func focus(at point: CGPoint) {
        // TODO: focusPointOfInterest + exposurePointOfInterest, AF/AE modes.
        print("control stub: focus \(point)")
    }

    func setTorch(_ on: Bool) {
        // TODO: torchMode on/off if device.hasTorch.
        print("control stub: torch \(on)")
    }

    func switchLens(id: String) {
        // TODO: swap session input to the lens with this uniqueID.
        print("control stub: lens \(id)")
    }
}
