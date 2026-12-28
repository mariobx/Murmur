//! Private composer state. Only a completed submission sends image bytes.
//! File paths are never handed to a vendor or stored in the chat.
use super::*;
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct Attachment {
    data: Arc<str>,
    preview: ImageId,
    aspect: f32,
    size: usize,
}

#[derive(Default, Clone)]
pub(super) struct Images {
    drafts: HashMap<String, Vec<Attachment>>,
    pending: HashMap<String, Vec<Attachment>>,
    release: Vec<ImageId>,
    page: usize,
    #[cfg(not(target_arch = "wasm32"))]
    picking: Option<(String, Rc<std::sync::mpsc::Receiver<Batch>>)>,
}

impl Images {
    pub(super) fn ready(&self, id: &str) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if self.picking.as_ref().is_some_and(|(target, _)| target == id) { return false; }
        !self.pending.contains_key(id)
    }

    pub(super) fn has(&self, id: &str) -> bool {
        self.drafts.get(id).is_some_and(|v| !v.is_empty())
    }

    pub(super) fn submit(&mut self, id: &str) -> Vec<String> {
        let Some(batch) = self.drafts.remove(id) else { return vec![] };
        let urls = batch.iter().map(|a| a.data.to_string()).collect();
        self.pending.insert(id.into(), batch);
        urls
    }

    pub(super) fn finish(&mut self, id: &str, accepted: bool) -> Vec<Attachment> {
        let batch = self.pending.remove(id).unwrap_or_default();
        if !accepted { return batch; }
        self.release.extend(batch.into_iter().map(|a| a.preview));
        Vec::new()
    }

    pub(super) fn replace(&mut self, id: &str, images: Vec<Attachment>) -> Vec<Attachment> {
        if images.is_empty() {
            self.drafts.remove(id)
        } else {
            self.drafts.insert(id.into(), images)
        }.unwrap_or_default()
    }

    pub(super) fn poll(&mut self, ctx: &mut Context) {
        for preview in self.release.drain(..) { ctx.remove_image(preview); }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some((id, rx)) = &self.picking {
            use std::sync::mpsc::TryRecvError;
            match rx.try_recv() {
                Ok(Ok(batch)) => self.append(ctx, id.clone(), batch),
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(80));
                    return;
                }
                Ok(Err(error)) => ctx.toast(None, error),
                Err(_) => ctx.toast(None, "Could not open the selected images."),
            }
            self.picking = None;
            ctx.request_repaint();
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn append(&mut self, ctx: &mut Context, id: String, batch: Vec<Prepared>) {
        if batch.is_empty() { return; }
        let current = self.drafts.entry(id).or_default();
        if current.len() + batch.len() > COUNT
            || current.iter().map(|a| a.size).sum::<usize>() + batch.iter().map(|a| a.size).sum::<usize>() > BYTES
        {
            ctx.toast(None, LIMIT);
            return;
        }
        current.extend(batch.into_iter().map(|a| Attachment {
            data: a.data, size: a.size,
            aspect: a.thumb.width() as f32 / a.thumb.height() as f32,
            preview: ctx.add_image(a.thumb.width(), a.thumb.height(), a.thumb.into_raw()),
        }));
        self.page = usize::MAX;
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn pick(&mut self, ctx: &mut Context, id: String, clipboard: bool) {
        if self.picking.is_some() { return; }
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        self.picking = Some((id, Rc::new(rx)));
        std::thread::spawn(move || { let _ = tx.send(load(clipboard)); });
        ctx.request_repaint_after(Duration::from_millis(40));
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn controls(&mut self, ui: &mut Ui, id: &str, supported: bool) {
        if !supported && !self.has(id) { return; }
        let picking = self.picking.is_some();
        let enabled = supported && !picking && self.ready(id);
        let columns = ((ui.available_width() / 54.0) as usize).max(1);
        let count = self.drafts.get(id).map_or(0, Vec::len);
        let pages = count.div_ceil(columns).max(1);
        self.page = self.page.min(pages - 1);
        ui.horizontal(|ui| {
            ui.spacing = 5.0;
            let label = if picking { "Loading…" } else { "+ Images" };
            if swarm_hud_button(ui, label, None, 74.0, enabled, false) {
                self.pick(ui.ctx, id.to_string(), false);
            }
            if pages > 1 {
                let label = format!("{} / {}  Next", self.page + 1, pages);
                if swarm_hud_button(ui, &label, None, 82.0, true, false) {
                    self.page = (self.page + 1) % pages;
                }
            } else if count > 0 {
                ui.styled_text(&format!("{count} attached"), small(10.5), TEXT_SECONDARY);
            }
        });
        ui.space(4.0);
        if !supported {
            ui.styled_text("Remove images to send in this chat.", small(10.5), SEMANTIC_AMBER);
        }
        let Some(items) = self.drafts.get_mut(id) else { return };
        let start = self.page * columns;
        let mut remove = None;
        let row = ui.allocate(vec2(ui.available_width(), 54.0));
        for (n, a) in items.iter().skip(start).take(columns).enumerate() {
            let tile = rect(row.min.x + n as f32 * 54.0, row.min.y + 2.0, 48.0, 48.0);
            let hit = rect(tile.max.x - 18.0, tile.min.y - 2.0, 20.0, 20.0);
            let x = ui.interact(ui.make_id(("remove_image", id, start + n)), hit, Sense::Click);
            if x.hovered { ui.ctx.cursor = Cursor::Pointer; }
            if x.clicked { remove = Some(start + n); }
            let size = vec2(a.aspect.min(1.0), (1.0 / a.aspect).min(1.0)) * 46.0;
            let mut p = ui.painter();
            p.fill(tile, Corner::Radius(7.0), BG_BLACK.alpha(0.7));
            p.image(Rect::from_center_size(tile.center(), size), Corner::Radius(5.0), a.preview,
                rect(0.0, 0.0, 1.0, 1.0), Color::WHITE);
            p.stroke(tile, Corner::Radius(7.0), 1.0, BORDER_STRONG);
            p.fill(hit, Corner::Capsule, if x.hovered { DOT_BAD } else { BG_BLACK.alpha(0.86) });
            for d in [vec2(3.5, 3.5), vec2(3.5, -3.5)] {
                p.line(hit.center() - d, hit.center() + d, 1.6, Color::WHITE);
            }
        }
        if let Some(n) = remove {
            self.release.push(items.remove(n).preview);
            if items.is_empty() { self.drafts.remove(id); }
            ui.ctx.request_repaint();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
use native::*;

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::{io::Cursor, sync::Arc};
    use base64::{Engine, engine::general_purpose::STANDARD};
    use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbaImage};

    pub(super) const BYTES: usize = 12 * 1024 * 1024;
    pub(super) const COUNT: usize = 16;
    pub(super) const LIMIT: &str = "Attach up to 16 images totaling 12 MiB after PNG conversion.";
    const INVALID: &str = "Choose a readable PNG, JPEG or WebP up to 32 megapixels.";
    pub(super) type Batch = Result<Vec<Prepared>, &'static str>;
    pub(super) struct Prepared {
        pub data: Arc<str>,
        pub thumb: RgbaImage,
        pub size: usize,
    }

    pub(super) fn prepare(frame: DynamicImage) -> Result<Prepared, &'static str> {
        if u64::from(frame.width()) * u64::from(frame.height()) > 32_000_000 { return Err(INVALID); }
        let thumb = if frame.width().max(frame.height()) <= 92 {
            frame.to_rgba8()
        } else { frame.thumbnail(92, 92).to_rgba8() };
        let mut out = Cursor::new(Vec::new());
        frame.write_to(&mut out, ImageFormat::Png).map_err(|_| INVALID)?;
        let bytes = out.into_inner();
        if bytes.len() > BYTES { return Err(LIMIT); }
        let mut url = String::from("data:image/png;base64,");
        STANDARD.encode_string(&bytes, &mut url);
        Ok(Prepared { data: url.into(), thumb, size: bytes.len() })
    }

    pub(super) fn load(clipboard: bool) -> Batch {
        if clipboard {
            let clip = arboard::Clipboard::new().and_then(|mut c| c.get_image())
                .map_err(|_| "No image or text on the clipboard.")?;
            let rgba = RgbaImage::from_raw(clip.width as u32, clip.height as u32, clip.bytes.into_owned())
                .ok_or(INVALID)?;
            return Ok(vec![prepare(rgba.into())?]);
        }
        // rfd's Linux portal backend uses Tokio. Never block the paint thread.
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()
            .map_err(|_| "File picker unavailable.")?;
        let files = runtime.block_on(rfd::AsyncFileDialog::new()
            .add_filter("Images", &["png", "jpg", "jpeg", "webp"]).pick_files())
            .unwrap_or_default();
        if files.len() > COUNT { return Err(LIMIT); }
        let mut batch = Vec::new();
        let mut remaining = BYTES;
        for file in files {
            let meta = file.path().metadata().map_err(|_| INVALID)?;
            if !meta.is_file() || meta.len() > 32 * 1024 * 1024 { return Err(INVALID); }
            let mut reader = ImageReader::open(file.path()).and_then(ImageReader::with_guessed_format)
                .map_err(|_| INVALID)?;
            if !matches!(reader.format(), Some(ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP)) {
                return Err(INVALID);
            }
            let mut limits = image::Limits::default();
            limits.max_alloc = Some(160 * 1024 * 1024);
            reader.limits(limits);
            let mut decoder = reader.into_decoder().map_err(|_| INVALID)?;
            let (w, h) = decoder.dimensions();
            if u64::from(w) * u64::from(h) > 32_000_000 { return Err(INVALID); }
            let orientation = decoder.orientation().ok();
            let mut frame = DynamicImage::from_decoder(decoder).map_err(|_| INVALID)?;
            if let Some(orientation) = orientation { frame.apply_orientation(orientation); }
            let item = prepare(frame)?;
            remaining = remaining.checked_sub(item.size).ok_or(LIMIT)?;
            batch.push(item);
        }
        Ok(batch)
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use image::DynamicImage;

    fn sample(w: u32, h: u32) -> Prepared {
        prepare(DynamicImage::new_rgba8(w, h)).unwrap()
    }

    #[test]
    fn preview_respects_aspect_ratio_and_never_enlarges_small_images() {
        assert_eq!(sample(640, 320).thumb.dimensions(), (92, 46));
        assert_eq!(sample(1, 900).thumb.dimensions(), (1, 92));
        assert_eq!(sample(30, 60).thumb.dimensions(), (30, 60));
    }

    #[test]
    fn picker_completion_and_rejected_send_stay_with_original_thread() {
        let mut ctx = Context::new();
        let mut chat = ChatState { agent: Some("b".into()), draft: "other".into(), ..Default::default() };
        let (tx, rx) = std::sync::mpsc::channel();
        chat.images.picking = Some(("a".into(), Rc::new(rx)));
        assert!(!chat.images.ready("a"));
        tx.send(Ok(vec![sample(8, 8), sample(4, 8)])).unwrap();
        chat.images.poll(&mut ctx);
        assert!(chat.images.ready("a") && !chat.images.has("b"));
        let images = chat.images.submit("a");
        assert_eq!(images.len(), 2);
        assert!(images.iter().all(|v| v.starts_with("data:image/png;base64,iVBOR")));
        assert!(!chat.images.ready("a") && !chat.images.has("a"));
        chat.finish_submission("a".into(), "check".into(), false);
        assert_eq!(chat.draft, "other");
        chat.show_agent(Some("a".into()));
        assert_eq!(chat.draft, "check");
        assert_eq!(chat.images.submit("a"), images);
        chat.finish_submission("a".into(), "check".into(), true);
        assert!(chat.images.ready("a") && !chat.images.has("a"));
        assert_eq!(chat.images.release.len(), 2);
    }

    #[test]
    fn remove_middle_thumbnail_keeps_order_and_failed_send_keeps_new_draft() {
        use rust_glass::input::Event;
        let mut ctx = Context::new();
        let mut chat = ChatState { agent: Some("a".into()), ..Default::default() };
        chat.images.append(&mut ctx, "a".into(), vec![sample(8,8),sample(8,4),sample(4,8)]);
        let mut frame = |events: &[Event]| {
            ctx.begin_frame(vec2(320., 280.), 1., 0., events);
            region(&mut ctx, "preview", rect(0., 0., 320., 200.), |ui| {
                chat.images.controls(ui, "a", true);
            });
            ctx.end_frame();
        };
        frame(&[]);
        frame(&[Event::PointerMoved(vec2(94., 52.))]);
        frame(&[Event::PointerDown]);
        frame(&[Event::PointerUp]);
        assert_eq!(chat.images.drafts["a"].len(), 2);
        assert_eq!(chat.images.drafts["a"][1].aspect, 0.5);
        let _ = chat.images.submit("a");
        chat.draft = "next".into();
        chat.finish_submission("a".into(), "earlier".into(), false);
        assert_eq!(chat.draft, "next");
        assert_eq!(chat.unsent["a"][0].1.len(), 2);
        assert!(!chat.images.has("a"));
    }
}
