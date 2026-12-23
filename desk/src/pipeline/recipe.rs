use super::{AMBER, BLUE, Lab, MINT, MUTED, Scenario, Setup, open, preflight, row, sample, text};
use anyhow::{Context as _, Result, bail};
use gpui::{Bounds, Context, MouseButton, Pixels, canvas, div, prelude::*, px, relative, rgb};
use replay_pipeline::{
    Refusal,
    rehearsal::{ArrivalTrace, FRAMES, Miss, Picture},
};
use serde_json::{Value, json};
use std::{cell::Cell, ffi::OsString, io::Read, rc::Rc};

fn load_trace(path: &OsString) -> Result<Box<ArrivalTrace>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(16385)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() <= 16384, "Arrival trace exceeds 16 KiB");
    let rows: Vec<[Option<u16>; 2]> = serde_json::from_slice(&bytes)?;
    rows.into_boxed_slice()
        .try_into()
        .map_err(|_| anyhow::anyhow!("Expected {FRAMES} A/B arrival pairs"))
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Test {
    #[serde(skip_serializing_if = "Option::is_none")]
    probe: Option<preflight::ProbeWindow>,
    schema: String,
    recipe: String,
    inspect: Option<usize>,
    arrivals: Option<Vec<[Option<u16>; 2]>>,
    fixture: Option<sample::Selection>,
}

impl Test {
    fn new(
        draft: Scenario,
        inspect: Option<usize>,
        trace: Option<&ArrivalTrace>,
        fixture: Option<sample::Selection>,
        probe: Option<preflight::ProbeWindow>,
    ) -> Self {
        Self {
            probe,
            schema: "replay-test-1".into(),
            recipe: draft.to_string(),
            inspect,
            arrivals: trace.map(|t| t.to_vec()),
            fixture,
        }
    }
    fn read(file: &OsString) -> Result<(Setup, Option<sample::Selection>)> {
        let mut bytes = Vec::new();
        std::fs::File::open(file)?
            .take(32769)
            .read_to_end(&mut bytes)?;
        Self::decode(&bytes)
    }

    fn load(file: &OsString, fixture: Option<&mut sample::Fixture>) -> Result<Setup> {
        let (setup, selection) = Self::read(file)?;
        match (fixture, selection) {
            (Some(f), Some(order)) => f.restore(&order)?,
            (None, None) => (),
            _ => {
                bail!("Supply the same --sample, --clips or --bank fixture type as the copied test")
            }
        }
        Ok(setup)
    }

    fn decode(bytes: &[u8]) -> Result<(Setup, Option<sample::Selection>)> {
        anyhow::ensure!(bytes.len() <= 32768, "Test exceeds 32 KiB");
        let t: Self = serde_json::from_slice(bytes)?;
        anyhow::ensure!(
            t.schema == "replay-test-1" && t.inspect.is_none_or(|i| i < FRAMES),
            "Invalid pipeline test"
        );
        let draft = t.recipe.parse::<Scenario>().map_err(anyhow::Error::msg)?;
        let trace = t
            .arrivals
            .map(|rows| {
                rows.into_boxed_slice()
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("Expected {FRAMES} A/B arrival pairs"))
            })
            .transpose()?;
        if let Some(p) = t.probe {
            p.validate(trace.as_deref())?;
        }
        if let Some(f) = &t.fixture {
            match (t.probe, f.bank) {
                (None, None) => (),
                (Some(p), Some(bank)) if p.rotation.map(sample::Loop::new) == Some(bank) => (),
                _ => bail!("Fixture does not match the probe cameras and source window"),
            }
        }
        Ok((
            Setup {
                draft,
                trace,
                inspect: t.inspect,
                probe: t.probe,
            },
            t.fixture,
        ))
    }
}

pub fn run(args: &[OsString]) -> Result<()> {
    if let [flag, file, grade, receiver, tail @ ..] = args
        && flag == "--inputs"
        && grade == "--graded"
    {
        let (later, json) = match tail {
            [] => (None, false),
            [f, path] if f == "--later" => (Some(path.as_ref()), false),
            [f, path, j] if f == "--later" && j == "--json" => (Some(path.as_ref()), true),
            _ => anyhow::bail!("Expected --graded RECEIVER.json [--later SECOND.json [--json]]"),
        };
        return super::preflight::open(file.as_ref(), Some(receiver.as_ref()), later, json);
    }
    if let [flag, file] = args
        && flag == "--window"
    {
        return super::combined::open(file.as_ref(), None);
    }
    if let [flag, file] = args
        && flag == "--inputs"
    {
        return super::preflight::open(file.as_ref(), None, None, false);
    }
    if let [flag, file] = args
        && flag == "--paced"
    {
        return super::paced::open(file.as_ref());
    }
    let (args, mode, frame) = match args {
        [rest @ .., mode, at] if mode == "--hq" => {
            let i = at.to_str().context("Expected HQ frame")?.parse::<usize>()?;
            anyhow::ensure!(i < FRAMES, "HQ frame must be 0–199");
            (rest, mode.to_str(), Some(i))
        }
        [rest @ .., mode]
            if mode == "--json" || mode == "--hq" || mode == "--sweep" || mode == "--test-json" =>
        {
            (rest, mode.to_str(), None)
        }
        _ => (args, None, None),
    };
    let (bank_args, alternate) = match args {
        [rest @ .., flag, path] if flag == "--look" => (rest, Some(std::path::Path::new(path))),
        rest => (rest, None),
    };
    if let [rest @ .., flag, dir, clf] = bank_args
        && flag == "--bank"
    {
        let bank = sample::Bank::load(dir.as_ref(), clf.as_ref(), alternate)?;
        let (setup, fixture) = match rest {
            [flag, file] if flag == "--window" && mode.is_none() => {
                return super::combined::open(file.as_ref(), Some(bank));
            }
            [flag, file, action, slot] if flag == "--window" && action == "--rehearse" => {
                let report = super::combined::load(file.as_ref())?;
                report.check_bank(&bank)?;
                let mut setup =
                    report.rehearsal(slot.to_str().context("Expected cut frame")?.parse()?)?;
                let fixture = bank.attach(&mut setup)?;
                (setup, fixture)
            }
            [flag, file] if flag == "--test" => {
                let (setup, selection) = Test::read(file)?;
                let cut = setup
                    .probe
                    .and_then(|p| p.rotation)
                    .context("Expected eight-camera cut")?;
                let mut fixture = bank.pair(cut);
                fixture.restore(&selection.context("Test did not include a bank")?)?;
                (setup, fixture)
            }
            _ => bail!(
                "Use --window FILE [--rehearse SOURCE] or --test FILE before --bank DIR FILE.clf"
            ),
        };
        return run_setup(setup, Some(fixture), mode, frame);
    }
    let (args, then) = match args {
        [rest @ .., flag, clf] if flag == "--then" => (rest, Some(std::path::Path::new(clf))),
        _ => (args, None),
    };
    let (args, paths) = match args {
        [rest @ .., flag, a, b, clf] if flag == "--sample" || flag == "--clips" => {
            (rest, Some((a, b, clf, flag == "--clips")))
        }
        _ if then.is_some() => bail!("--then requires --sample or --clips with the first CLF"),
        _ => (args, None),
    };
    let mut fixture = paths
        .map(|(a, b, clf, clips)| {
            sample::Fixture::load(a.as_ref(), b.as_ref(), clf.as_ref(), then, clips)
        })
        .transpose()?;
    let setup = settings(args, fixture.as_mut())?;
    run_setup(setup, fixture, mode, frame)
}

fn run_setup(
    setup: Setup,
    fixture: Option<sample::Fixture>,
    mode: Option<&str>,
    frame: Option<usize>,
) -> Result<()> {
    let Setup {
        draft,
        ref trace,
        inspect,
        probe,
    } = setup;
    match mode {
        Some("--test-json") => {
            let t = Test::new(
                draft,
                inspect,
                trace.as_deref(),
                fixture.as_ref().map(sample::Fixture::selected),
                probe,
            );
            println!("{}", serde_json::to_string(&t)?);
            Ok(())
        }
        Some("--hq") => fixture
            .context("--hq requires --sample, --clips or --bank")?
            .export(
                draft,
                trace.as_deref(),
                frame.or(inspect).unwrap_or(draft.at),
            ),
        Some("--json" | "--sweep") => {
            let mut report = evidence(draft, trace.as_deref())?;
            if let Some(probe) = probe {
                report["probe"] = json!(probe);
                report["assumed_write_ticks"] = json!(1);
            }
            if let Some(at) = inspect {
                report["inspection_frame"] = json!(at);
            }
            if mode == Some("--sweep") && report["status"] == "simulated" {
                let sweep = super::sweep::compare(draft, trace.as_deref())
                    .context("Cannot evaluate every render lead")?;
                report["lead_sweep"] = json!(sweep);
            }
            if let Some(rows) = trace {
                report["arrival_offsets"] = json!(&rows[..]);
            }
            if let Some(fixture) = fixture {
                report["sample"] = fixture.describe(draft)?;
            }
            println!("{report}");
            Ok(())
        }
        _ => open(setup, fixture.map(sample::Monitor::new)),
    }
}

fn settings(args: &[OsString], fixture: Option<&mut sample::Fixture>) -> Result<Setup> {
    if let [flag, file, action, slot] = args
        && (flag == "--inputs" || flag == "--window")
        && action == "--rehearse"
    {
        anyhow::ensure!(fixture.is_none(), "Probe rehearsals have no media fixture");
        let frame = slot.to_str().context("Expected cut frame")?.parse()?;
        return if flag == "--window" {
            super::combined::load(file.as_ref())?.rehearsal(frame)
        } else {
            preflight::rehearsal(file.as_ref(), frame)
        };
    }
    if let [flag, file] = args
        && flag == "--test"
    {
        return Test::load(file, fixture);
    }
    let (args, trace) = match args {
        [rest @ .., flag, file] if flag == "--arrivals" => (rest, Some(load_trace(file)?)),
        _ => (args, None),
    };
    let draft = match args {
        [] => Scenario::default(),
        [code] => code
            .to_str()
            .context("expected a pipeline code")?
            .parse::<Scenario>()
            .map_err(anyhow::Error::msg)?,
        _ => bail!(
            "usage: replay-desk --pipeline [RECIPE [--arrivals TRACE.json] | --test TEST.json] [--sample|--clips A.v210 B.v210 FILE.clf [--then SECOND.clf]] [--json|--hq [FRAME]|--sweep|--test-json]"
        ),
    };
    Ok(Setup {
        draft,
        trace,
        inspect: None,
        probe: None,
    })
}

fn evidence(s: Scenario, trace: Option<&ArrivalTrace>) -> Result<Value> {
    let report = match s.run_with(trace) {
        Ok(report) => report,
        Err(Refusal::Late) => {
            return Ok(json!({
                "offline": true, "recipe": s.to_string(), "status": "edit_too_late",
                "minimum_notice": s.minimum_notice()
            }));
        }
        Err(error) => bail!("cannot simulate: {error:?}"),
    };
    let frames = report
        .frames
        .iter()
        .map(|f| {
            let p = f.plan;
            let miss = f.miss().map(|cause| match cause {
                Miss::Lost => "lost",
                Miss::LateArrival => "late_arrival",
                Miss::Read => "read",
                Miss::Render => "render",
            });
            json!({
                "miss": miss,
                "source": p.decision.source, "source_tick": p.decision.timestamp,
                "proxy_flow": p.proxy.flow, "hq_flow": p.production.flow,
                "revision": p.decision.revision, "transform": p.decision.transform,
                "earliest": p.earliest, "latest_dispatch": p.latest_dispatch,
                "delivery_due": p.delivery, "recorded": f.recorded, "resident": f.resident,
                "started": f.started, "finished": f.finished,
                "superseded_start": f.superseded.map(|(start, _)| start),
                "superseded_hq_flow": f.superseded.map(|(_,grain)| grain.flow),
                "reused_input": f.reused,
                "capacity_wait": f.capacity_wait,
                "pool_wait": f.pool_wait,
                "handoff_due": p.render_by, "presentation": p.decision.presentation
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({
        "offline": true, "recipe": s.to_string(), "status": "simulated", "hz": 50,
        "edit_at": s.at, "misses": report.misses, "discarded": report.invalidated,
        "retained_slots": s.reuse, "reused_inputs": report.frames.iter().filter(|f| f.reused).count(),
        "return_at": (s.end < FRAMES).then_some(s.end),
        "return_handoff": report.frames.get(s.end).map(|f| f.picture() == Some(Picture::Original)),
        "edit_handoff": report.frames[s.at].revised_output() == Some(s.change),
        "peak_ready": report.peak_ready, "pressure_ticks": report.pressure_ticks, "frames": frames
    }))
}

impl Lab {
    fn open_test(&self, code: &str, cx: &mut Context<Self>) -> (&'static str, u32) {
        let Ok((setup, selection)) = Test::decode(code.as_bytes()) else {
            return ("Invalid test · Check format or size", AMBER);
        };
        let monitor = if let Some(selection) = selection {
            let Some(m) = self.sample.as_ref().and_then(|m| m.fork(&selection).ok()) else {
                return ("Open matching media type and CLFs first", AMBER);
            };
            Some(m)
        } else {
            None
        };
        match super::window(cx, setup, monitor) {
            Ok(()) => ("Test opened in new window", MINT),
            Err(_) => ("Unable to open test window", AMBER),
        }
    }

    pub(super) fn share(&mut self, paste: bool, cx: &mut Context<Self>) {
        self.notice = Some(if paste {
            let code = cx
                .read_from_clipboard()
                .and_then(|i| i.text())
                .unwrap_or_default();
            if code.trim_start().starts_with('{') {
                self.open_test(&code, cx)
            } else {
                match code.parse() {
                    Ok(draft) => {
                        self.replace(draft);
                        ("Recipe loaded", MINT)
                    }
                    Err(_) => ("Expected recipe or test", AMBER),
                }
            }
        } else {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(self.draft.to_string()));
            if self.trace.is_some() {
                ("Recipe only · Copy test includes trace", AMBER)
            } else {
                ("Recipe copied", MINT)
            }
        });
        cx.notify();
    }

    pub(super) fn header(&self, cx: &Context<Self>) -> gpui::Div {
        let shown = self.draft;
        let inspect = self.inspect;
        let grade = self.sample.as_ref().map(sample::Monitor::selected);
        let history = |redo: bool| {
            let label = if redo { "Redo" } else { "Undo" };
            let enabled = if redo {
                !self.redo.is_empty()
            } else {
                !self.undo.is_empty()
            };
            text(label, if enabled { BLUE } else { 0x657383 })
                .id(label)
                .p_1()
                .rounded_md()
                .when(enabled, |el| {
                    el.cursor_pointer()
                        .hover(|el| el.bg(rgb(0x25435b)))
                        .on_click(cx.listener(move |lab, _, _, cx| {
                            if lab.draft == shown {
                                lab.history(redo);
                                cx.notify();
                            }
                        }))
                })
        };
        let action = |paste| {
            let label = if paste { "Paste" } else { "Copy recipe" };
            text(label, BLUE)
                .id(label)
                .p_1()
                .rounded_md()
                .cursor_pointer()
                .hover(|el| el.bg(rgb(0x25435b)))
                .on_click(cx.listener(move |lab, _, _, cx| {
                    if lab.draft == shown {
                        lab.share(paste, cx);
                    }
                }))
        };
        row()
            .flex_wrap()
            .child(div().text_2xl().child("Pipeline rehearsal"))
            .child(text("OFFLINE   /   50 fps", MUTED))
            .child(
                row()
                    .flex_wrap()
                    .child(history(false))
                    .child(history(true))
                    .when_some(self.notice, |el, (notice, color)| {
                        el.child(text(notice, color))
                    })
                    .child(action(false))
                    .child(action(true))
                    .child(
                        text("Copy test", BLUE)
                            .id("copy-test")
                            .p_1()
                            .cursor_pointer()
                            .hover(|el| el.bg(rgb(0x25435b)))
                            .on_click(cx.listener(move |lab, _, _, cx| {
                                let current = lab.sample.as_ref().map(sample::Monitor::selected);
                                if lab.draft == shown && lab.inspect == inspect && current == grade
                                {
                                    let test = Test::new(
                                        shown,
                                        inspect,
                                        lab.trace.as_deref(),
                                        current,
                                        lab.probe,
                                    );
                                    let json = serde_json::to_string(&test).unwrap();
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(json));
                                    lab.notice =
                                        Some(("Paste to compare or save as test.json", MINT));
                                    cx.notify();
                                }
                            })),
                    ),
            )
    }
}

pub(super) fn chart(s: Scenario, cx: &Context<Lab>) -> gpui::Div {
    let bounds = Rc::new(Cell::new(Bounds::<Pixels>::default()));
    let measured = bounds.clone();
    div()
        .relative()
        .cursor_pointer()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |lab, event: &gpui::MouseDownEvent, _, cx| {
                let b = bounds.get();
                if lab.draft != s || b.size.width <= px(0.) {
                    return;
                }
                let fraction = (event.position.x - b.origin.x) / b.size.width;
                let at = ((fraction.clamp(0., 1.) * FRAMES as f32) as usize).min(FRAMES - 1);
                lab.inspect = Some(at);
                cx.notify();
            }),
        )
        .child(
            canvas(move |b, _, _| measured.set(b), |_, _, _, _| {})
                .absolute()
                .size_full(),
        )
}

pub(super) fn marker(at: usize, color: u32) -> gpui::Div {
    div()
        .absolute()
        .top_0()
        .left(relative(at as f32 / FRAMES as f32))
        .w(px(2.))
        .h_full()
        .bg(rgb(color))
}
