# mcap-videoify

Convert CompressedImage topics in an MCAP file into foxglove.CompressedVideo frames.

**What it does**
- **Transcodes images to video:** Reads image frames from supported `CompressedImage` topics and writes `foxglove.CompressedVideo` messages.
- **Pass-through H.264:** If an input frame is already H.264, it is copied through without re-encoding.
- **Multi-topic aware:** Handles one or more topics; writes per-topic video streams (`<topic>_video`).
- **Downscales when large:** Optionally resizes frames to respect encoder limits.
- **Experimental AV1:** Can encode AV1 and write `format="av1"` in the output (nonstandard in foxglove viewers).

**Supported Inputs**
- **foxglove.CompressedImage (protobuf):** H.264 passed through; JPEG/PNG decoded and re-encoded if needed.
- **sensor_msgs/CompressedImage (ros1msg + ros1):** ROS1 layout parsed directly; H.264 passed through; JPEG/PNG re-encoded.

Note: Only the image payload is handled. Audio and other modalities are not processed.

**Build**
- **Prereqs:** Rust 1.70+ recommended.
- **Build/Run:** `cargo run -r -- <file.mcap> [options]`

**Quick Start**
- `cargo run -r -- /path/to/file.mcap`
- `cargo run -r -- /path/to/file.mcap --topic /camera/image/compressed`

**Examples**
- H.264 with bitrate and downscale limit:
  `cargo run -r -- /path/to/file.mcap --output out.mcap --bitrate 8000000 --max-area 9437184 --codec h264`
- Only a specific topic:
  `cargo run -r -- /path/to/file.mcap --topic /camera/image/compressed`
- AV1 (experimental):
  `cargo run -r -- /path/to/file.mcap --topic /camera/image/compressed --codec av1 --av1-quantizer 100 --av1-speed 6 --fps 30 --keyint 60`

**Options**
- `--output, -o`: Output MCAP path. Default `compressed_video.mcap`.
- `--bitrate, -b`: H.264 bitrate (bps) for re-encoding non-H.264 inputs. Default `10000000`.
- `--topic, -t`: Topic filter. Single name or comma-separated list. Processes all supported topics if omitted.
- `--max-area, -A`: Max area (W×H) for encoder; frames larger than this are downscaled. Default `9437184` (~3072×3072; OpenH264 limit).
- `--codec`: `h264` (default) or `av1` (experimental). AV1 writes `format="av1"` which some tools may not yet consume.
- `--av1-quantizer`: AV1 quantizer 0–255 (lower = better quality, larger bitrate). Default `100`.
- `--av1-speed`: AV1 speed preset 0–10 (lower = slower/better). Default `6`.
- `--fps`: AV1 nominal fps; sets `time_base = 1/fps`. Default `30`.
- `--fps-auto`: Estimate fps per topic from timestamps (~first 200 msgs), snapping to common rates; falls back to `--fps`.
- `--threads`: AV1 encode threads (defaults to CPU cores).
- `--tiles`: AV1 tiles count; can increase parallelism at some efficiency cost.
- `--keyint`: AV1 max keyframe interval.

**Behavior Notes**
- **Per-topic output:** Output topic is `<input_topic>_video` with `foxglove.CompressedVideo` schema.
- **Progress reporting:** Prints frames processed and an estimate of total when MCAP summary is present.
- **Resizing policy:** When `W×H > --max-area`, frames are proportionally downscaled and snapped to even dimensions.

**Limitations**
- **Experimental AV1:** `format="av1"` is not universally supported in foxglove viewers.
- **Image-only:** Only `CompressedImage` topics are consumed; other message types are ignored.
- **No audio:** Audio tracks are not generated.

**Troubleshooting**
- **“No CompressedImage frames found”:** Check topic names and that the schema is foxglove protobuf or ROS1 CompressedImage.
- **Viewer can’t play AV1:** Re-run with `--codec h264`.
- **Large frames rejected:** Lower `--max-area` or switch to H.264 if AV1 settings stall on very large frames.

**Development**
- Run on a sample: `cargo run -r -- ./example.mcap --topic /camera/image/compressed`
- Format/lint: use your editor’s Rust tools; the project has no special make targets.
