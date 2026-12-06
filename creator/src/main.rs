use anyhow::{Context, Result, ensure};
use replay_media::{Event, FORMAT, Recording};
use std::{io::Write, path::PathBuf, sync::mpsc};
use tempfile::NamedTempFile;
use wgpu::*;

const WIDTH: u32 = 1920;
const HEIGHT: u32 = 1080;
const FPS: u32 = 50;
const RADIUS: f32 = 42.;
const TARGET: [f32; 4] = [1200., 480., 1540., 1000.];

fn simulate(frames: u32) -> (Vec<[f32; 2]>, Vec<Event>) {
    let mut positions = Vec::new();
    let mut events = Vec::new();
    let (mut x, mut y) = (160., 190.);
    let (mut vx, mut vy) = (650., -210.);
    let mut inside = false;
    for frame in 0..frames {
        let mut event = |kind: &str| {
            events.push(Event {
                frame,
                kind: kind.into(),
            })
        };
        if frame > 0 {
            for _ in 0..4 {
                let dt = 1. / (4 * FPS) as f32;
                vy += 900. * dt;
                x += vx * dt;
                y += vy * dt;
                for (position, velocity, max, low, high) in [
                    (&mut x, &mut vx, WIDTH, "left wall", "right wall"),
                    (&mut y, &mut vy, HEIGHT, "ceiling", "floor"),
                ] {
                    let far = max as f32 - RADIUS;
                    if *position < RADIUS {
                        *position = 2. * RADIUS - *position;
                        *velocity = -*velocity;
                        event(low);
                    } else if *position > far {
                        *position = 2. * far - *position;
                        *velocity = -*velocity;
                        event(high);
                    }
                }
            }
        }
        let in_target =
            (TARGET[0]..=TARGET[2]).contains(&x) && (TARGET[1]..=TARGET[3]).contains(&y);
        if inside != in_target {
            event(if in_target {
                "target enter"
            } else {
                "target exit"
            });
        }
        inside = in_target;
        positions.push([x, y]);
    }
    (positions, events)
}

struct Renderer {
    device: Device,
    queue: Queue,
    pipeline: ComputePipeline,
    bindings: BindGroup,
    params: Buffer,
    pixels: Buffer,
    background: Buffer,
    staging: Buffer,
}

impl Renderer {
    async fn new(bytes: u64) -> Result<Self> {
        let adapter = Instance::default()
            .request_adapter(&RequestAdapterOptions::default())
            .await?;
        let info = adapter.get_info();
        eprintln!("Compute adapter: {} ({:?})", info.name, info.device_type);
        let (device, queue) = adapter.request_device(&DeviceDescriptor::default()).await?;
        let buffer = |size, usage| {
            device.create_buffer(&BufferDescriptor {
                label: None,
                size,
                usage,
                mapped_at_creation: false,
            })
        };
        let pixels = buffer(
            bytes,
            BufferUsages::STORAGE | BufferUsages::COPY_SRC | BufferUsages::COPY_DST,
        );
        let background = buffer(bytes, BufferUsages::COPY_SRC | BufferUsages::COPY_DST);
        let staging = buffer(bytes, BufferUsages::COPY_DST | BufferUsages::MAP_READ);
        let params = buffer(48, BufferUsages::UNIFORM | BufferUsages::COPY_DST);
        let module = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("ball court"),
            source: ShaderSource::Wgsl(include_str!("court.wgsl").into()),
        });
        let pipeline = device.create_compute_pipeline(&ComputePipelineDescriptor {
            label: None,
            layout: None,
            module: &module,
            entry_point: Some("render"),
            compilation_options: Default::default(),
            cache: None,
        });
        let bindings = device.create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                BindGroupEntry {
                    binding: 0,
                    resource: params.as_entire_binding(),
                },
                BindGroupEntry {
                    binding: 1,
                    resource: pixels.as_entire_binding(),
                },
            ],
        });
        Ok(Self {
            device,
            queue,
            pipeline,
            bindings,
            params,
            pixels,
            background,
            staging,
        })
    }

    fn render(&self, ball: Option<[f32; 2]>, out: &mut impl Write) -> Result<()> {
        let [x, y] = ball.unwrap_or([-1000., -1000.]);
        // One invocation owns eight adjacent pixels (five complete u32 words).
        let left = ((x - RADIUS - 2.).max(0.) as u32 / 8) * 8;
        let top = (y - RADIUS - 2.).max(0.) as u32;
        let right = if ball.is_some() {
            ((x + RADIUS + 2.).ceil() as u32).min(WIDTH)
        } else {
            WIDTH
        };
        let bottom = if ball.is_some() {
            ((y + RADIUS + 2.).ceil() as u32).min(HEIGHT)
        } else {
            HEIGHT
        };
        let mut uniform = Vec::with_capacity(48);
        for v in [x, y, RADIUS, 0.].into_iter().chain(TARGET) {
            uniform.extend(v.to_le_bytes());
        }
        for v in [left, top, WIDTH, HEIGHT] {
            uniform.extend(v.to_le_bytes());
        }
        self.queue.write_buffer(&self.params, 0, &uniform);
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let bytes = self.pixels.size();
        if ball.is_some() {
            encoder.copy_buffer_to_buffer(&self.background, 0, &self.pixels, 0, bytes);
        }
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bindings, &[]);
            pass.dispatch_workgroups((right - left).div_ceil(64), (bottom - top).div_ceil(8), 1);
        }
        let dest = if ball.is_some() {
            &self.staging
        } else {
            &self.background
        };
        encoder.copy_buffer_to_buffer(&self.pixels, 0, dest, 0, bytes);
        self.queue.submit([encoder.finish()]);
        if ball.is_some() {
            let (tx, rx) = mpsc::channel();
            let slice = self.staging.slice(..);
            slice.map_async(MapMode::Read, move |r| {
                let _ = tx.send(r);
            });
            self.device.poll(PollType::Wait)?;
            rx.recv()??;
            out.write_all(&slice.get_mapped_range())?;
            self.staging.unmap();
        }
        Ok(())
    }
}

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let sidecar = PathBuf::from(args.next().context("usage: replay-create OUTPUT.json")?);
    ensure!(
        args.next().is_none() && sidecar.extension().is_some_and(|e| e == "json"),
        "usage: replay-create OUTPUT.json"
    );
    let video = sidecar.with_extension("raw");
    ensure!(
        !video.try_exists()? && !sidecar.try_exists()?,
        "output already exists"
    );
    let dir = sidecar
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let frames = FPS * 60;
    let (positions, events) = simulate(frames);
    let recording = Recording {
        video: video.file_name().unwrap().into(),
        format: FORMAT.into(),
        width: WIDTH,
        height: HEIGHT,
        fps: FPS,
        frames,
        events,
    };
    let renderer = pollster::block_on(Renderer::new(recording.frame_bytes() as u64))?;
    let mut raw = NamedTempFile::new_in(dir)?;
    let mut meta = NamedTempFile::new_in(dir)?;
    recording.write(&mut meta)?;
    renderer.render(None, &mut std::io::sink())?;
    for pos in positions {
        renderer.render(Some(pos), &mut raw)?;
    }
    raw.as_file().sync_all()?;
    meta.as_file().sync_all()?;
    raw.persist_noclobber(&video)?;
    if let Err(err) = meta.persist_noclobber(&sidecar) {
        std::fs::remove_file(&video).context("rolling back video after sidecar publish failed")?;
        return Err(err.into());
    }
    eprintln!(
        "{frames} frames, {} events: {}",
        recording.events.len(),
        sidecar.display()
    );
    Ok(())
}
