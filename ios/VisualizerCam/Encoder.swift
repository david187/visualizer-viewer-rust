import Foundation
import VideoToolbox
import CoreMedia

/// HEVC hardware encoder stub (next phase).
///
/// Planned shape:
/// - VTCompressionSession, kCMVideoCodecType_HEVC (H.264 fallback),
///   real-time mode, low-latency rate control, keyframe every ~2 s and
///   on demand (desktop sends {"type":"keyframe"} after connect/seek).
/// - Input: CMSampleBuffers from AVCaptureVideoDataOutput.
/// - Output: for each encoded frame, extract NAL units from the
///   CMSampleBuffer (AVCC length-prefixed), prepend VPS/SPS/PPS on
///   keyframes, wrap in the protocol video-frame message
///   (docs/protocol.md) and hand to Listener.sendFramed.
final class Encoder {
    private var session: VTCompressionSession?

    func configure(width: Int32, height: Int32, fps: Int32, bitrate: Int) {
        // TODO: VTCompressionSessionCreate with HEVC, set
        // kVTCompressionPropertyKey_RealTime = true,
        // kVTCompressionPropertyKey_ProfileLevel, AverageBitRate,
        // MaxKeyFrameInterval, AllowFrameReordering = false (low latency).
        _ = (width, height, fps, bitrate)
    }

    func encode(_ sampleBuffer: CMSampleBuffer) {
        // TODO: VTCompressionSessionEncodeFrame with output callback that
        // forwards NAL units to the listener.
        _ = sampleBuffer
    }

    func invalidate() {
        if let session {
            VTCompressionSessionInvalidate(session)
            self.session = nil
        }
    }
}
