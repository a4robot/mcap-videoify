use anyhow::{Context, Result};
use camino::Utf8Path;
use image::io::Reader as ImageReader;
use image::imageops::FilterType;
use memmap::Mmap;
use openh264::encoder::{Encoder, EncoderConfig};
use openh264::formats::YUVBuffer;
use rav1e::prelude as av1;
use protobuf::descriptor::FileDescriptorSet;
use protobuf::reflect::FileDescriptor;
use protobuf::Message;
use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::File;
use std::io::BufWriter;
use std::io::Cursor;
use std::sync::Arc;
use std::{env, fs};
use std::process;
use byteorder::{LittleEndian, ReadBytesExt};
use std::io::Read;
use num_cpus;

mod foxglove {
    include!(concat!(env!("OUT_DIR"), "/generated_protos/mod.rs"));
}

fn map_mcap<P: AsRef<Utf8Path>>(p: P) -> Result<Mmap> {
    let fd = fs::File::open(p.as_ref()).context("Couldn't open MCAP file")?;
    unsafe { Mmap::map(&fd) }.context("Couldn't map MCAP file")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Codec { H264, AV1 }

struct CliArgs {
    input: String,
    output: String,
    bitrate_bps: u32,
    topics: Option<Vec<String>>,
    max_area: u64,
    codec: Codec,
    av1_quantizer: usize,
    av1_speed: usize,
    fps: u32,
    keyint: Option<u64>,
    threads: Option<usize>,
}

fn print_usage(program: &str) {
    println!(
        "Usage:\n  {prog} <input.mcap> [options]\n\nOptions:\n  -o, --output <file>       Output MCAP (default: compressed_video.mcap)\n  -b, --bitrate <bps>       H.264 bitrate for re-encode (default: 10000000)\n  -t, --topic <name[,..]>   Process only these topic(s)\n  -A, --max-area <pixels>   Limit WxH for encoder; downscale if larger (default: 9437184)\n      --codec <h264|av1>    Output codec (default: h264; av1 is experimental)\n      --av1-quantizer <q>   AV1 quality 0-255 (default: 100; lower=better)\n      --av1-speed <0..10>   AV1 speed preset (default: 6; lower=slower/better)\n      --fps <n>             AV1 nominal fps (time_base=1/fps) (default: 30)\n      --keyint <n>          AV1 max keyframe interval\n      --threads <n>         AV1 threads (default: CPU cores)\n  -h, --help                Show this help\n",
        prog = program
    );
}

fn parse_args() -> Result<CliArgs> {
    let raw = env::args().collect::<Vec<_>>();
    if raw.len() <= 1 {
        print_usage(raw.get(0).map(|s| s.as_str()).unwrap_or("mcap-videoify"));
        process::exit(0);
    }
    let args = raw.into_iter().skip(1).collect::<Vec<_>>();

    let mut output = String::from("compressed_video.mcap");
    let mut bitrate_bps: u32 = 10_000_000;
    let mut input: Option<String> = None;
    let mut topics: Option<Vec<String>> = None;
    let mut max_area: u64 = 9_437_184; // ~3072x3072 OpenH264 limit
    let mut codec = Codec::H264;
    let mut av1_quantizer: usize = 100; // 0 best quality .. 255 worst
    let mut av1_speed: usize = 6; // 0 slow/best .. 10 fast/worst
    let mut fps: u32 = 30;
    let mut keyint: Option<u64> = None;
    let mut threads: Option<usize> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--" => {
                for j in (i + 1)..args.len() {
                    if input.is_none() { input = Some(args[j].clone()); }
                }
                break;
            }
            "-o" | "--output" => {
                i += 1; if i >= args.len() { anyhow::bail!("Missing value for --output"); }
                output = args[i].clone();
            }
            "-b" | "--bitrate" => {
                i += 1; if i >= args.len() { anyhow::bail!("Missing value for --bitrate"); }
                let v: u64 = args[i].parse().with_context(|| format!("Invalid bitrate: {}", args[i]))?;
                bitrate_bps = u32::try_from(v).context("Bitrate too large for u32")?;
            }
            "-t" | "--topic" | "--topics" => {
                i += 1; if i >= args.len() { anyhow::bail!("Missing value for --topic"); }
                let val = args[i].trim();
                let list = if val.contains(',') { val.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect::<Vec<_>>() } else { vec![val.to_string()] };
                topics = Some(list);
            }
            "-A" | "--max-area" => {
                i += 1; if i >= args.len() { anyhow::bail!("Missing value for --max-area"); }
                max_area = args[i].parse().with_context(|| format!("Invalid --max-area: {}", args[i]))?;
                if max_area < 4 { anyhow::bail!("--max-area too small"); }
            }
            "--codec" => {
                i += 1; if i >= args.len() { anyhow::bail!("Missing value for --codec"); }
                match args[i].to_lowercase().as_str() {
                    "h264" => codec = Codec::H264,
                    "av1" => codec = Codec::AV1,
                    other => anyhow::bail!(format!("Unsupported codec: {}", other)),
                }
            }
            "--av1-quantizer" => {
                i += 1; if i >= args.len() { anyhow::bail!("Missing value for --av1-quantizer"); }
                av1_quantizer = args[i].parse().with_context(|| format!("Invalid --av1-quantizer: {}", args[i]))?;
            }
            "--av1-speed" => {
                i += 1; if i >= args.len() { anyhow::bail!("Missing value for --av1-speed"); }
                av1_speed = args[i].parse().with_context(|| format!("Invalid --av1-speed: {}", args[i]))?;
            }
            "--fps" => {
                i += 1; if i >= args.len() { anyhow::bail!("Missing value for --fps"); }
                let v: u64 = args[i].parse().with_context(|| format!("Invalid --fps: {}", args[i]))?;
                fps = u32::try_from(v).context("--fps too large")?;
                if fps == 0 { anyhow::bail!("--fps must be > 0"); }
            }
            "--keyint" => {
                i += 1; if i >= args.len() { anyhow::bail!("Missing value for --keyint"); }
                let v: u64 = args[i].parse().with_context(|| format!("Invalid --keyint: {}", args[i]))?;
                if v == 0 { anyhow::bail!("--keyint must be > 0"); }
                keyint = Some(v);
            }
            "--threads" => {
                i += 1; if i >= args.len() { anyhow::bail!("Missing value for --threads"); }
                let v: u64 = args[i].parse().with_context(|| format!("Invalid --threads: {}", args[i]))?;
                threads = Some(usize::try_from(v).context("--threads too large")?);
            }
            s if s == "-h" || s == "--help" => {
                print_usage(env::args().next().as_deref().unwrap_or("mcap-videoify"));
                process::exit(0);
            }
            s if s.starts_with('-') => anyhow::bail!("Unknown flag: {}", s),
            other => {
                if input.is_none() { input = Some(other.to_string()); }
            }
        }
        i += 1;
    }

    if input.is_none() {
        print_usage(env::args().next().as_deref().unwrap_or("mcap-videoify"));
        process::exit(0);
    }
    let input = input.unwrap();

    Ok(CliArgs { input, output, bitrate_bps, topics, max_area, codec, av1_quantizer, av1_speed, fps, keyint, threads })
}

fn read_it() -> Result<()> {
    let cli = parse_args()?;

    let mapped = map_mcap(&cli.input)?;

    let mut set = FileDescriptorSet::new();
    set.file
        .push(foxglove::CompressedVideo::file_descriptor().proto().clone());
    set.file.push(
        ::protobuf::well_known_types::timestamp::file_descriptor()
            .proto()
            .clone(),
    );

    let cow = Cow::from(set.write_to_bytes().unwrap());

    let compressed_video_schema = mcap::Schema {
        name: "foxglove.CompressedVideo".to_string(),
        encoding: "protobuf".to_string(),
        data: cow.clone(),
    };

    // Map of topic -> channel for the topic
    let mut topic_channels: HashMap<String, mcap::Channel> = HashMap::new();

    enum AnyEncoder {
        H264 { enc: Encoder, w: u32, h: u32 },
        AV1 { ctx: av1::Context<u8>, w: u32, h: u32 },
    }
    let mut encoders_by_topic: HashMap<String, AnyEncoder> = HashMap::new();

    fn rgb_to_i420(rgb: &image::RgbImage) -> (Vec<u8>, Vec<u8>, Vec<u8>, usize, usize) {
        let w = rgb.width() as usize;
        let h = rgb.height() as usize;
        let mut y = vec![0u8; w * h];
        let mut u = vec![0u8; (w/2) * (h/2)];
        let mut v = vec![0u8; (w/2) * (h/2)];
        for j in 0..h {
            for i in 0..w {
                let p = rgb.get_pixel(i as u32, j as u32);
                let r = p[0] as f32; let g = p[1] as f32; let b = p[2] as f32;
                let yy = (0.299*r + 0.587*g + 0.114*b).round().clamp(0.0, 255.0) as u8;
                y[j*w + i] = yy;
            }
        }
        for j in (0..h).step_by(2) {
            for i in (0..w).step_by(2) {
                let mut sum_u = 0f32; let mut sum_v = 0f32; let mut cnt = 0f32;
                for dj in 0..2 { for di in 0..2 {
                    if j+dj < h && i+di < w {
                        let p = rgb.get_pixel((i+di) as u32, (j+dj) as u32);
                        let r = p[0] as f32; let g = p[1] as f32; let b = p[2] as f32;
                        let uu = -0.168736*r - 0.331264*g + 0.5*b + 128.0;
                        let vv = 0.5*r - 0.418688*g - 0.081312*b + 128.0;
                        sum_u += uu; sum_v += vv; cnt += 1.0;
                    }
                }}
                let uu = (sum_u / cnt).round().clamp(0.0, 255.0) as u8;
                let vv = (sum_v / cnt).round().clamp(0.0, 255.0) as u8;
                let si = (j/2) * (w/2) + (i/2);
                u[si] = uu; v[si] = vv;
            }
        }
        (y, u, v, w, h)
    }

    let mut video_mcap = mcap::Writer::new(BufWriter::new(
        File::create(&cli.output).unwrap(),
    ))
    .unwrap();

    for message in mcap::MessageStream::new(&mapped)? {
        let full_message = message.unwrap();
        let ch = full_message.channel.clone();
        let schema = ch.schema.as_ref().unwrap().clone();

        // Topic filter
        if let Some(list) = &cli.topics {
            if !list.iter().any(|t| t == &ch.topic) { continue; }
        }

        if schema.name.ne("foxglove.CompressedImage") && schema.name.ne("sensor_msgs/CompressedImage") {
            continue;
        }

        // foxglove.CompressedImage (protobuf)
        if schema.name == "foxglove.CompressedImage" {
            if schema.encoding != "protobuf" { continue; }
            let set_proto = FileDescriptorSet::parse_from_bytes(&schema.data)?;
            let descriptors = FileDescriptor::new_dynamic_fds(set_proto.file, &[]).unwrap();
            // fixme - why index 1?
            let msg = descriptors[1]
                .message_by_full_name(".foxglove.CompressedImage")
                .unwrap();
            let parsed = msg.parse_from_bytes(&full_message.data)?;

        println!("{:?}", msg);
            let timestamp = msg
            .field_by_name("timestamp")
            .unwrap()
            .get_singular_field_or_default(parsed.as_ref());

            let frame_id = msg
            .field_by_name("frame_id")
            .unwrap()
            .get_singular_field_or_default(parsed.as_ref());

            let data = msg
            .field_by_name("data")
            .unwrap()
            .get_singular_field_or_default(parsed.as_ref());
        // Optional: input format field
            let input_format = msg
            .field_by_name("format")
            .and_then(|f| Some(f.get_singular_field_or_default(parsed.as_ref()).to_string()))
            .unwrap_or_default();
            let topic = std::format!("{topic}_video", topic = ch.topic);

            let mut out_format = String::new();
            let mut out_bytes_vec: Option<Vec<u8>> = None;

            if input_format.eq_ignore_ascii_case("h264") {
                // Pass-through H.264
                out_format = "h264".to_string();
                out_bytes_vec = Some(data.to_bytes().unwrap().to_vec());
            } else {
                // Decode image and (optionally) downscale
                let reader = ImageReader::new(Cursor::new(data.to_bytes().unwrap()))
                    .with_guessed_format()
                    .expect("Cursor io never fails");
                let mut img = reader.decode()?;

                // Decide encoder dimensions (per-topic, first frame defines size)
                let (enc_w, enc_h) = if let Some((_enc, w, h)) = encoders_by_topic.get(&topic) {
                    (*w, *h)
                } else {
                    let (sw, sh) = (img.width(), img.height());
                    let mut tw = sw as f64;
                    let mut th = sh as f64;
                    let area = (sw as u64) * (sh as u64);
                    if area > cli.max_area {
                        let scale = (cli.max_area as f64 / area as f64).sqrt();
                        tw = (tw * scale).floor();
                        th = (th * scale).floor();
                    }
                    // Even dimensions for YUV420
                    let mut tw = tw.max(2.0) as u32 & !1;
                    let mut th = th.max(2.0) as u32 & !1;
                    if tw == 0 { tw = 2; }
                    if th == 0 { th = 2; }
                // Create encoder and cache
                match cli.codec {
                    Codec::H264 => {
                        let enc = Encoder::with_config(EncoderConfig::new(tw, th).set_bitrate_bps(cli.bitrate_bps)).unwrap();
                        encoders_by_topic.insert(topic.clone(), AnyEncoder::H264 { enc, w: tw, h: th });
                    }
                    Codec::AV1 => {
                        let mut enc_cfg = av1::EncoderConfig::with_speed_preset((cli.av1_speed as u8).min(10));
                        enc_cfg.width = tw as usize;
                        enc_cfg.height = th as usize;
                        enc_cfg.time_base = av1::Rational { num: 1, den: cli.fps as u64 };
                        enc_cfg.bit_depth = 8;
                        enc_cfg.chroma_sampling = av1::ChromaSampling::Cs420;
                        enc_cfg.low_latency = true;
                        enc_cfg.quantizer = cli.av1_quantizer;
                        if let Some(k) = cli.keyint { enc_cfg.set_key_frame_interval(1, k); }
                        let mut cfg = av1::Config::default().with_encoder_config(enc_cfg);
                        let threads = cli.threads.unwrap_or_else(|| num_cpus::get());
                        if threads > 0 { cfg = cfg.with_threads(threads); }
                        let ctx = cfg.new_context().unwrap();
                        encoders_by_topic.insert(topic.clone(), AnyEncoder::AV1 { ctx, w: tw, h: th });
                    }
                }
                (tw, th)
                };

                if img.width() != enc_w || img.height() != enc_h {
                    img = img.resize_exact(enc_w, enc_h, FilterType::Lanczos3);
                }
                let rgb8 = img.to_rgb8();
                let width = usize::try_from(rgb8.width()).unwrap();
                let height = usize::try_from(rgb8.height()).unwrap();

                match encoders_by_topic.get_mut(&topic).unwrap() {
                    AnyEncoder::H264 { enc, .. } => {
                        let yuv = YUVBuffer::with_rgb(width, height, &rgb8);
                        let bitstream = enc.encode(&yuv).unwrap();
                        out_format = "h264".to_string();
                        out_bytes_vec = Some(bitstream.to_vec());
                    }
                    AnyEncoder::AV1 { ctx, .. } => {
                        let (y, u, v, w, _h) = rgb_to_i420(&rgb8);
                        let mut frame = ctx.new_frame();
                        frame.planes[0].copy_from_raw_u8(&y, w, 1);
                        frame.planes[1].copy_from_raw_u8(&u, w/2, 1);
                        frame.planes[2].copy_from_raw_u8(&v, w/2, 1);
                        ctx.send_frame(frame).unwrap();
                        let mut out = Vec::new();
                        loop {
                            match ctx.receive_packet() {
                                Ok(pkt) => { out.extend_from_slice(&pkt.data); break; }
                                Err(av1::EncoderStatus::NeedMoreData) => { break; }
                                Err(av1::EncoderStatus::EnoughData) => { continue; }
                                Err(_) => { break; }
                            }
                        }
                        out_format = "av1".to_string();
                        out_bytes_vec = Some(out);
                    }
                }
            }

            let mut out_msg = foxglove::CompressedVideo::CompressedVideo::new();

        let bytes = timestamp
            .to_message()
            .unwrap()
            .write_to_bytes_dyn()
            .unwrap();
        let time =
            protobuf::well_known_types::timestamp::Timestamp::parse_from_bytes(bytes.as_slice())
                .unwrap();
        out_msg.timestamp.mut_or_insert_default().seconds = time.seconds;
        out_msg.timestamp.mut_or_insert_default().nanos = time.nanos;

            out_msg.frame_id = frame_id.to_string();
            out_msg.format = out_format;
            out_msg.data = out_bytes_vec.unwrap_or_default();

        let out_bytes: Vec<u8> = out_msg.write_to_bytes().unwrap();

            let channel = topic_channels.entry(topic.clone()).or_insert_with_key(|key| {
                let new_channel = mcap::Channel {
                    schema: Some(Arc::new(compressed_video_schema.to_owned())),
                    topic: key.to_string(),
                    message_encoding: "protobuf".to_string(),
                    metadata: std::collections::BTreeMap::new(),
                };

                video_mcap
                    .add_channel(&new_channel)
                    .expect("Couldn't write channel");

                return new_channel;
            });

            let message = mcap::Message {
                channel: Arc::new(channel.to_owned()),
                data: Cow::from(out_bytes),
                log_time: full_message.log_time,
                publish_time: full_message.publish_time,
                sequence: full_message.sequence,
            };

            if out_msg.data.len() > 0 { video_mcap.write(&message).unwrap(); }
            continue;
        }

        // sensor_msgs/CompressedImage (ROS1)
        if !(schema.encoding == "ros1msg" && ch.message_encoding == "ros1") { continue; }

        let mut cur = Cursor::new(&full_message.data);
        let _seq = cur.read_u32::<LittleEndian>()?;
        let secs = cur.read_u32::<LittleEndian>()? as i64;
        let nsecs = cur.read_u32::<LittleEndian>()? as i32;
        let frame_len = cur.read_u32::<LittleEndian>()? as usize;
        let mut frame_buf = vec![0u8; frame_len];
        cur.read_exact(&mut frame_buf)?;
        let frame_id_ros = String::from_utf8_lossy(&frame_buf).to_string();
        let fmt_len = cur.read_u32::<LittleEndian>()? as usize;
        let mut fmt_buf = vec![0u8; fmt_len];
        cur.read_exact(&mut fmt_buf)?;
        let fmt = String::from_utf8_lossy(&fmt_buf).to_string();
        let data_len = cur.read_u32::<LittleEndian>()? as usize;
        let mut img_buf = vec![0u8; data_len];
        cur.read_exact(&mut img_buf)?;

        let topic = std::format!("{topic}_video", topic = ch.topic);
        let mut out_msg = foxglove::CompressedVideo::CompressedVideo::new();
        out_msg.timestamp.mut_or_insert_default().seconds = secs;
        out_msg.timestamp.mut_or_insert_default().nanos = nsecs;
        out_msg.frame_id = frame_id_ros;

        if fmt.eq_ignore_ascii_case("h264") && cli.codec == Codec::H264 {
            out_msg.format = "h264".to_string();
            out_msg.data = img_buf;
        } else {
            let reader = ImageReader::new(Cursor::new(&img_buf))
                .with_guessed_format()
                .expect("Cursor io never fails");
            let mut img = reader.decode()?;

            let (enc_w, enc_h) = if let Some((_enc, w, h)) = encoders_by_topic.get(&topic) {
                (*w, *h)
            } else {
                let (sw, sh) = (img.width(), img.height());
                let mut tw = sw as f64;
                let mut th = sh as f64;
                let area = (sw as u64) * (sh as u64);
                if area > cli.max_area {
                    let scale = (cli.max_area as f64 / area as f64).sqrt();
                    tw = (tw * scale).floor();
                    th = (th * scale).floor();
                }
                let mut tw = tw.max(2.0) as u32 & !1;
                let mut th = th.max(2.0) as u32 & !1;
                if tw == 0 { tw = 2; }
                if th == 0 { th = 2; }
                match cli.codec {
                    Codec::H264 => {
                        let enc = Encoder::with_config(EncoderConfig::new(tw, th).set_bitrate_bps(cli.bitrate_bps)).unwrap();
                        encoders_by_topic.insert(topic.clone(), AnyEncoder::H264 { enc, w: tw, h: th });
                    }
                    Codec::AV1 => {
                        let mut enc_cfg = av1::EncoderConfig::with_speed_preset((cli.av1_speed as u8).min(10));
                        enc_cfg.width = tw as usize;
                        enc_cfg.height = th as usize;
                        enc_cfg.time_base = av1::Rational { num: 1, den: cli.fps as u64 };
                        enc_cfg.bit_depth = 8;
                        enc_cfg.chroma_sampling = av1::ChromaSampling::Cs420;
                        enc_cfg.low_latency = true;
                        enc_cfg.quantizer = cli.av1_quantizer;
                        if let Some(k) = cli.keyint { enc_cfg.set_key_frame_interval(1, k); }
                        let mut cfg = av1::Config::default().with_encoder_config(enc_cfg);
                        let threads = cli.threads.unwrap_or_else(|| num_cpus::get());
                        if threads > 0 { cfg = cfg.with_threads(threads); }
                        let ctx = cfg.new_context().unwrap();
                        encoders_by_topic.insert(topic.clone(), AnyEncoder::AV1 { ctx, w: tw, h: th });
                    }
                }
                (tw, th)
            };

            if img.width() != enc_w || img.height() != enc_h {
                img = img.resize_exact(enc_w, enc_h, FilterType::Lanczos3);
            }
            let rgb8 = img.to_rgb8();
            let width = usize::try_from(rgb8.width()).unwrap();
            let height = usize::try_from(rgb8.height()).unwrap();
            match encoders_by_topic.get_mut(&topic).unwrap() {
                AnyEncoder::H264 { enc, .. } => {
                    let yuv = YUVBuffer::with_rgb(width, height, &rgb8);
                    let bitstream = enc.encode(&yuv).unwrap();
                    out_msg.format = "h264".to_string();
                    out_msg.data = bitstream.to_vec();
                }
                AnyEncoder::AV1 { ctx, .. } => {
                    let (y, u, v, w, _h) = rgb_to_i420(&rgb8);
                    let mut frame = ctx.new_frame();
                    frame.planes[0].copy_from_raw_u8(&y, w, 1);
                    frame.planes[1].copy_from_raw_u8(&u, w/2, 1);
                    frame.planes[2].copy_from_raw_u8(&v, w/2, 1);
                    ctx.send_frame(frame).unwrap();
                    let mut out = Vec::new();
                    loop {
                        match ctx.receive_packet() {
                            Ok(pkt) => { out.extend_from_slice(&pkt.data); break; }
                            Err(av1::EncoderStatus::NeedMoreData) => { break; }
                            Err(av1::EncoderStatus::EnoughData) => { continue; }
                            Err(_) => { break; }
                        }
                    }
                    out_msg.format = "av1".to_string();
                    out_msg.data = out;
                }
            }
        }

        let out_bytes: Vec<u8> = out_msg.write_to_bytes().unwrap();
        let channel = topic_channels.entry(topic.clone()).or_insert_with_key(|key| {
            let new_channel = mcap::Channel {
                schema: Some(Arc::new(compressed_video_schema.to_owned())),
                topic: key.to_string(),
                message_encoding: "protobuf".to_string(),
                metadata: std::collections::BTreeMap::new(),
            };

            video_mcap
                .add_channel(&new_channel)
                .expect("Couldn't write channel");

            return new_channel;
        });
        let message = mcap::Message {
            channel: Arc::new(channel.to_owned()),
            data: Cow::from(out_bytes),
            log_time: full_message.log_time,
            publish_time: full_message.publish_time,
            sequence: full_message.sequence,
        };
        if out_msg.data.len() > 0 { video_mcap.write(&message).unwrap(); }
    }

    video_mcap.finish().unwrap();
    Ok(())
}

fn main() {
    read_it().unwrap();
}
