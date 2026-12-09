//! Storybook's `Timeline/Markdown image retry` story and `--scene markdown-image-retry`:
//! an inline Markdown image (`https://images.example.test/prism-comparison.png`) whose first read
//! fails (`503`), renders the quiet broken click-to-retry card inside the fixed 240 pt stage, and
//! auto-recovers on the 1 s backoff retry with zero layout shift on surrounding prose.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use opencode_kit::model::{Assistant, Message, Part};
use rune::{El, Key, Play};

use crate::App;
use crate::palette::Pal;
use crate::stories::{Story, Trigger, frame, replay, sid, stage};

const IMAGE_URL: &str = "https://images.example.test/prism-comparison.png";
const IMAGE_ALT: &str = "Prism inner border comparison";
const MESSAGE_ID: &str = "msg_zzzzmdretry";

const KEYS: &[Trigger] = &[
    replay(reset_and_play),
    Trigger { key: 'c', label: "Click-to-retry now", run: retry_now },
    Trigger { key: 'l', label: "Open lightbox independently", run: open_lightbox },
    Trigger { key: 'e', label: "Escape", run: |_, tx| tx.press(Key::Escape) },
];

fn comparison_png() -> &'static [u8] {
    static PNG: OnceLock<Vec<u8>> = OnceLock::new();
    PNG.get_or_init(|| {
        let (w, h) = (1200u32, 720u32);
        let border = 8u32;
        let img = image::RgbaImage::from_fn(w, h, |x, y| {
            if x < border || y < border || x >= w - border || y >= h - border {
                return image::Rgba([232, 236, 244, 255]);
            }
            if (w / 2 - 2..=w / 2 + 2).contains(&x) {
                return image::Rgba([30, 34, 44, 255]);
            }
            let right = x > w / 2;
            let u = (x % (w / 2)) as f32 / (w / 2) as f32;
            let v = y as f32 / h as f32;
            let (a, b) = if right {
                ([34.0, 152.0, 126.0], [42.0, 88.0, 196.0])
            } else {
                ([196.0, 92.0, 62.0], [136.0, 58.0, 142.0])
            };
            let t = (u * 0.65 + v * 0.35).clamp(0.0, 1.0);
            let ch = |i: usize| (a[i] + (b[i] - a[i]) * t) as u8;
            image::Rgba([ch(0), ch(1), ch(2), 255])
        });
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).ok();
        out.into_inner()
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn fetch_from_test_server(base: &str) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    use std::time::Duration;

    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    let agent = AGENT.get_or_init(|| {
        net_trust::agent_config()
            .timeout_global(Some(Duration::from_secs(5)))
            .http_status_as_error(false)
            .max_redirects(0)
            .proxy(None)
            .build()
            .into()
    });
    let target = format!("{}/prism-comparison.png", base.trim_end_matches('/'));
    let mut resp = agent.get(&target).call().map_err(|e| format!("GET {IMAGE_URL}: {e}"))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("GET {IMAGE_URL}: http status: {status}"));
    }
    let mut bytes = Vec::new();
    resp.body_mut()
        .as_reader()
        .take(8 << 20)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("GET {IMAGE_URL}: {e}"))?;
    Ok(bytes)
}

fn install_flaky_fetch(s: &App, calls: Arc<AtomicUsize>) {
    #[cfg(not(target_arch = "wasm32"))]
    let live_origin = std::env::var("OPENCODE_MD_IMAGE_TEST_SERVER")
        .ok()
        .filter(|v| v.starts_with("http://127.0.0.1:") || v.starts_with("http://[::1]:"));
    s.composer_ext.attach.store.markdown.set_fetch(
        Arc::new(|_: &str, _: &str| Err("not in the storybook".into())),
        Arc::new(move |url: &str| {
            if url != IMAGE_URL {
                return Err(format!("GET {url}: offline in storybook"));
            }
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(origin) = &live_origin {
                return fetch_from_test_server(origin);
            }
            let n = calls.fetch_add(1, Ordering::AcqRel);
            if n == 0 {
                Err(format!("GET {IMAGE_URL}: http status: 503"))
            } else {
                Ok(comparison_png().to_vec())
            }
        }),
    );
}

fn setup(s: &mut App) {
    crate::stories::scenes::open_scene(s);
    s.finish_stream();
    install_flaky_fetch(s, Arc::new(AtomicUsize::new(0)));
    let body = format!(
        "Captured the inner hairline before and after snapping the inset radius:\n\n![{IMAGE_ALT}]({IMAGE_URL})\n\nThe paragraph below the stage stays anchored at the exact same vertical offset before and after the image arrives."
    );
    let reply = Assistant {
        id: MESSAGE_ID.into(),
        completed: Some(1),
        parts: vec![Part::Text { text: body }].into(),
        ..Default::default()
    };
    let prompt = Message::User {
        id: "msg_zzzzmdprompt".into(),
        text: "Can you share the prism inner border comparison?".into(),
    };
    let session = sid(s);
    if let Some(t) = s.transcripts.get_mut(&session) {
        t.messages = vec![prompt, Message::Assistant(reply)];
    }
}

fn reset_and_play(s: &mut App, _: &mut Play<App>) {
    setup(s);
}

fn retry_now(s: &mut App, _: &mut Play<App>) {
    let dir = s.default_dir.as_str().to_owned();
    if s.composer_ext.attach.store.markdown.retry_image(Some(&dir), IMAGE_URL) {
        rune::Tracked::touch(&s.composer_ext.attach.store);
    }
}

fn open_lightbox(s: &mut App, tx: &mut Play<App>) {
    let dir = s.default_dir.as_str().to_owned();
    let id = format!("md-image:t-{MESSAGE_ID}-0:{IMAGE_URL}:{IMAGE_ALT}:0");
    session_view::images::view_markdown_image(s, &id, IMAGE_ALT, Some(&dir), IMAGE_URL, tx);
}

fn view(s: &App, p: &Pal) -> El {
    frame(p, "story-session")
        .w(820.0)
        .max_w(820.0)
        .h_full()
        .max_h(760.0)
        .child(crate::view::story_session(s, p))
}

rune_register::register!(crate::stories::STORY_LIST: Story = [
    Story {
        path: "Timeline/Markdown image retry",
        scene: |s| {
            setup(s);
            stage(s, view);
        },
        knobs: &[],
        keys: KEYS,
        variants: &[],
    },
]);

rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("markdown-image-retry", setup),
]);