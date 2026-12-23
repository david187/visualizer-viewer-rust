import SwiftUI

/// VisualizerCam — companion app that turns iPhone/iPad into a USB camera
/// for visualizer-viewer-rust. Skeleton only: preview + TCP listener +
/// capability handshake. Video encode/send is stubbed (see Encoder.swift).
/// NOTE: not compiled/verified yet (no Xcode in the dev VM).
@main
struct VisualizerCamApp: App {
    @StateObject private var camera = CameraManager()
    @StateObject private var listener = Listener()

    var body: some Scene {
        WindowGroup {
            ContentView()
                .environmentObject(camera)
                .environmentObject(listener)
                .onAppear {
                    camera.start()
                    listener.camera = camera
                    listener.start()
                }
        }
    }
}
