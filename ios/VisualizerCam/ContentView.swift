import SwiftUI
import AVFoundation

struct ContentView: View {
    @EnvironmentObject var camera: CameraManager
    @EnvironmentObject var listener: Listener

    var body: some View {
        ZStack {
            CameraPreview(session: camera.session)
                .ignoresSafeArea()
            VStack {
                Spacer()
                VStack(alignment: .leading, spacing: 4) {
                    Text("VisualizerCam")
                        .font(.headline)
                    Text(listener.statusText)
                        .font(.subheadline)
                    Text(camera.statusText)
                        .font(.caption)
                    ForEach(listener.log.suffix(4), id: \.self) { line in
                        Text(line).font(.caption2).foregroundColor(.secondary)
                    }
                }
                .padding(12)
                .background(.black.opacity(0.55))
                .foregroundColor(.white)
                .cornerRadius(12)
                .padding()
            }
        }
    }
}

/// AVCaptureVideoPreviewLayer wrapped for SwiftUI.
struct CameraPreview: UIViewRepresentable {
    let session: AVCaptureSession

    func makeUIView(context: Context) -> PreviewView {
        let view = PreviewView()
        view.previewLayer.session = session
        view.previewLayer.videoGravity = .resizeAspectFill
        return view
    }

    func updateUIView(_ uiView: PreviewView, context: Context) {}

    final class PreviewView: UIView {
        override class var layerClass: AnyClass { AVCaptureVideoPreviewLayer.self }
        var previewLayer: AVCaptureVideoPreviewLayer { layer as! AVCaptureVideoPreviewLayer }
    }
}
