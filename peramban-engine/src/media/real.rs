use super::*;
use crate::layout::Picture;
use std::sync::atomic::AtomicU32;
use windows::Win32::Foundation::{
    E_FAIL, E_NOTIMPL, HANDLE, RECT, STG_E_INVALIDFUNCTION, S_FALSE, S_OK,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGR, IWICBitmap, IWICImagingFactory,
    WICBitmapCacheOnDemand,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::SetEvent;
use windows_core::{implement, IUnknown, Interface, OutRef, Ref, Result, BOOL, BSTR, HRESULT};

#[implement(IMFMediaEngineNotify)]
struct Ear(Hear);
impl IMFMediaEngineNotify_Impl for Ear_Impl {
    fn EventNotify(&self, event: u32, param1: usize, _: u32) -> Result<()> {
        if event == MF_MEDIA_ENGINE_EVENT_NOTIFYSTABLESTATE.0 as u32 {
            // SAFETY: for this event the parameter is an event to set.
            return unsafe { SetEvent(HANDLE(param1 as *mut _)) };
        }
        (self.0)(event);
        Ok(())
    }
}

#[implement(IMFMediaSourceExtensionNotify)]
struct SourceEar(Hear);
impl IMFMediaSourceExtensionNotify_Impl for SourceEar_Impl {
    fn OnSourceOpen(&self) {
        (self.0)(on::OPEN);
    }
    fn OnSourceEnded(&self) {}
    fn OnSourceClose(&self) {}
}

#[implement(IMFSourceBufferNotify)]
struct BufferEar(Hear, u32);
impl IMFSourceBufferNotify_Impl for BufferEar_Impl {
    fn OnUpdateStart(&self) {}
    fn OnAbort(&self) {}
    fn OnError(&self, _: HRESULT) {
        (self.0)(self.1 + on::BROKEN);
    }
    fn OnUpdate(&self) {}
    fn OnUpdateEnd(&self) {
        (self.0)(self.1 + on::DONE);
    }
}

/// Hands the source for streaming to the engine when that asks for its address.
#[implement(IMFMediaEngineExtension)]
struct Finder(IUnknown);
impl IMFMediaEngineExtension_Impl for Finder_Impl {
    fn CanPlayType(&self, _: BOOL, _: &BSTR) -> Result<MF_MEDIA_ENGINE_CANPLAY> {
        Ok(MF_MEDIA_ENGINE_CANPLAY_NOT_SUPPORTED)
    }
    fn BeginCreateObject(
        &self,
        _: &BSTR,
        _: Ref<IMFByteStream>,
        kind: MF_OBJECT_TYPE,
        _: OutRef<IUnknown>,
        callback: Ref<IMFAsyncCallback>,
        state: Ref<IUnknown>,
    ) -> Result<()> {
        if kind != MF_OBJECT_MEDIASOURCE {
            return Err(E_NOTIMPL.into());
        }
        unsafe {
            let r = MFCreateAsyncResult(None::<&IUnknown>, callback.as_ref(), state.as_ref())?;
            r.SetStatus(S_OK)?;
            MFInvokeCallback(&r)
        }
    }
    fn CancelObjectCreation(&self, _: Ref<IUnknown>) -> Result<()> {
        Ok(())
    }
    fn EndCreateObject(&self, _: Ref<IMFAsyncResult>) -> Result<IUnknown> {
        Ok(self.0.clone())
    }
}

/// A [`File`] as Windows wants to read it.
#[implement(IStream)]
struct Stream(Arc<File>, Mutex<u64>);
impl ISequentialStream_Impl for Stream_Impl {
    fn Read(&self, to: *mut core::ffi::c_void, n: u32, got: *mut u32) -> HRESULT {
        if to.is_null() {
            return E_FAIL;
        }
        // SAFETY: the caller has room for `n` bytes there.
        let b = unsafe {
            std::ptr::write_bytes(to.cast::<u8>(), 0, n as usize);
            std::slice::from_raw_parts_mut(to.cast::<u8>(), n as usize)
        };
        let mut at = lock(&self.1);
        let Some(done) = self.0.read(*at, b) else {
            return E_FAIL;
        };
        *at += done as u64;
        if !got.is_null() {
            unsafe { *got = done as u32 };
        }
        if done < n as usize {
            S_FALSE
        } else {
            S_OK
        }
    }
    fn Write(&self, _: *const core::ffi::c_void, _: u32, _: *mut u32) -> HRESULT {
        STG_E_INVALIDFUNCTION
    }
}
impl IStream_Impl for Stream_Impl {
    fn Seek(&self, by: i64, from: STREAM_SEEK, to: *mut u64) -> Result<()> {
        let mut at = lock(&self.1);
        let start = match from {
            STREAM_SEEK_CUR => *at,
            STREAM_SEEK_END => self.0.total,
            _ => 0,
        };
        *at = start.checked_add_signed(by).ok_or(STG_E_INVALIDFUNCTION)?;
        if !to.is_null() {
            unsafe { *to = *at };
        }
        Ok(())
    }
    fn SetSize(&self, _: u64) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn CopyTo(&self, _: Ref<IStream>, _: u64, _: *mut u64, _: *mut u64) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Commit(&self, _: &STGC) -> Result<()> {
        Ok(())
    }
    fn Revert(&self) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Stat(&self, s: *mut STATSTG, _: &STATFLAG) -> Result<()> {
        if s.is_null() {
            return Err(E_FAIL.into());
        }
        unsafe {
            *s = STATSTG {
                r#type: STGTY_STREAM.0 as u32,
                cbSize: self.0.total,
                ..Default::default()
            };
        }
        Ok(())
    }
    fn Clone(&self) -> Result<IStream> {
        Ok(Stream(self.0.clone(), Mutex::new(*lock(&self.1))).into())
    }
}

/// Every thread that touches Media Foundation has to say so once.
fn join() -> Result<()> {
    static START: std::sync::Once = std::sync::Once::new();
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        START.call_once(|| {
            let _ = MFStartup(MF_VERSION, 0);
        });
    }
    Ok(())
}

fn factory() -> Result<IMFMediaEngineClassFactory> {
    join()?;
    unsafe { CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_ALL) }
}

fn attributes(hear: &Hear) -> Result<IMFAttributes> {
    let mut a = None;
    unsafe {
        MFCreateAttributes(&mut a, 4)?;
        let a = a.ok_or(E_FAIL)?;
        let ear: IMFMediaEngineNotify = Ear(hear.clone()).into();
        a.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &ear)?;
        let source: IMFMediaSourceExtensionNotify = SourceEar(hear.clone()).into();
        a.SetUnknown(&MF_MSE_CALLBACK, &source)?;
        a.SetUINT32(
            &MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT,
            DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32,
        )?;
        Ok(a)
    }
}

/// Whether data of this type can be streamed by a script.
pub fn can_stream(kind: &str) -> bool {
    thread_local! {
        static SOURCE: Option<IMFMediaSourceExtension> = (|| {
            let f: IMFMediaEngineClassFactoryEx = factory()?.cast()?;
            let hear: Hear = Arc::new(|_| {});
            unsafe { f.CreateMediaSourceExtension(0, &attributes(&hear)?) }
        })()
        .ok();
    }
    SOURCE.with(|s| {
        s.as_ref()
            .is_some_and(|s| unsafe { s.IsTypeSupported(&kind.into()) }.as_bool())
    })
}

struct Inner {
    engine: IMFMediaEngineEx,
    stop: AtomicBool,
    seen: AtomicBool,
    /// Show the frame again though it is the same.
    again: AtomicBool,
    /// Size on the screen.
    width: AtomicU32,
    height: AtomicU32,
}
// SAFETY: see the contract at the top of `media.rs`.
unsafe impl Send for Inner {}
unsafe impl Sync for Inner {}

pub struct Player {
    inner: Arc<Inner>,
    source: Option<IMFMediaSourceExtension>,
    buffers: Vec<IMFSourceBuffer>,
    hear: Hear,
}
// SAFETY: as above.
unsafe impl Send for Player {}

impl Drop for Player {
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::Relaxed);
        let inner = self.inner.clone();
        // May wait for a part of the file that is on its way.
        let _ = std::thread::Builder::new()
            .name("media-end".into())
            .spawn(move || {
                let _ = join();
                let _ = unsafe { inner.engine.Shutdown() };
            });
    }
}

/// The type of a file as Windows knows it.
fn known(mime: &str) -> &str {
    match mime {
        "audio/mp3" | "audio/mpeg3" | "audio/x-mp3" => "audio/mpeg",
        "audio/x-m4a" | "audio/m4a" => "audio/mp4",
        "audio/x-wav" | "audio/wave" => "audio/wav",
        "video/x-m4v" | "video/quicktime" => "video/mp4",
        m => m,
    }
}

impl Player {
    /// Play a file. Waits for its beginning.
    pub fn file(f: &Arc<File>, mime: &str, film: u64, hear: Hear, show: Show) -> Option<Player> {
        let make = || -> Result<Player> {
            unsafe {
                let e = factory()?.CreateInstance(0, &attributes(&hear)?)?;
                let s: IStream = Stream(f.clone(), Mutex::new(0)).into();
                let s = MFCreateMFByteStreamOnStream(&s)?;
                let kind = windows_core::HSTRING::from(known(mime));
                s.cast::<IMFAttributes>()?
                    .SetString(&MF_BYTESTREAM_CONTENT_TYPE, &kind)?;
                let e: IMFMediaEngineEx = e.cast()?;
                let _ = e.SetPreload(MF_MEDIA_ENGINE_PRELOAD_METADATA);
                e.SetSourceFromByteStream(&s, &"http://localhost/media".into())?;
                Ok(Player::new(e, None, film, hear.clone(), show))
            }
        };
        make().ok()
    }

    /// Play what a script sends, see `MediaSource`.
    pub fn stream(film: u64, hear: Hear, show: Show) -> Option<Player> {
        let make = || -> Result<Player> {
            unsafe {
                let f = factory()?;
                let a = attributes(&hear)?;
                let more: IMFMediaEngineClassFactoryEx = f.cast()?;
                let s = more.CreateMediaSourceExtension(0, &a)?;
                let finder: IMFMediaEngineExtension = Finder(s.cast()?).into();
                a.SetUnknown(&MF_MEDIA_ENGINE_EXTENSION, &finder)?;
                let e: IMFMediaEngineEx = f.CreateInstance(0, &a)?.cast()?;
                e.SetSource(&"peramban-stream://1".into())?;
                e.Load()?;
                Ok(Player::new(e, Some(s), film, hear.clone(), show))
            }
        };
        make().ok()
    }

    fn new(
        engine: IMFMediaEngineEx,
        source: Option<IMFMediaSourceExtension>,
        film: u64,
        hear: Hear,
        show: Show,
    ) -> Player {
        let inner = Arc::new(Inner {
            engine,
            stop: AtomicBool::new(false),
            seen: AtomicBool::new(true),
            again: AtomicBool::new(false),
            width: AtomicU32::new(0),
            height: AtomicU32::new(0),
        });
        let i = inner.clone();
        let _ = std::thread::Builder::new()
            .name("media-frames".into())
            .spawn(move || {
                let _ = join();
                let _ = frames(&i, film, &show);
            });
        Player {
            inner,
            source,
            buffers: Vec::new(),
            hear,
        }
    }

    pub fn info(&self) -> Info {
        let e = &self.inner.engine;
        unsafe {
            let (mut w, mut h) = (0, 0);
            let ready = e.GetReadyState();
            if ready > 0 && e.HasVideo().as_bool() {
                let _ = e.GetNativeVideoSize(Some(&mut w), Some(&mut h));
            }
            Info {
                time: e.GetCurrentTime(),
                duration: e.GetDuration(),
                size: (w, h),
                ready,
                paused: e.IsPaused().as_bool(),
                ended: e.IsEnded().as_bool(),
                seeking: e.IsSeeking().as_bool(),
                sound: e.HasAudio().as_bool(),
            }
        }
    }

    pub fn play(&self) {
        let _ = unsafe { self.inner.engine.Play() };
    }
    pub fn pause(&self) {
        let _ = unsafe { self.inner.engine.Pause() };
    }
    pub fn seek(&self, to: f64) {
        let _ = unsafe { self.inner.engine.SetCurrentTime(to) };
    }
    pub fn sound(&self, muted: bool, volume: f64) {
        unsafe {
            let _ = self.inner.engine.SetMuted(muted);
            let _ = self.inner.engine.SetVolume(volume.clamp(0.0, 1.0));
        }
    }
    pub fn rate(&self, r: f64) {
        unsafe {
            let _ = self.inner.engine.SetDefaultPlaybackRate(r);
            let _ = self.inner.engine.SetPlaybackRate(r);
        }
    }
    pub fn repeat(&self, on: bool) {
        let _ = unsafe { self.inner.engine.SetLoop(on) };
    }

    /// Whether the user sees the page. Sound goes on without.
    pub fn see(&self, on: bool) {
        self.inner.again.store(on, Ordering::Relaxed);
        self.inner.seen.store(on, Ordering::Relaxed);
    }

    /// How large it is shown, in CSS pixels.
    pub fn fit(&self, w: f32, h: f32) {
        let i = &self.inner;
        let (w, h) = (w as u32, h as u32);
        let old = (
            i.width.swap(w, Ordering::Relaxed),
            i.height.swap(h, Ordering::Relaxed),
        );
        if old != (w, h) {
            i.again.store(true, Ordering::Relaxed);
        }
    }

    /// From where to where there is data: of a buffer, or of the whole.
    pub fn ranges(&self, buffer: Option<usize>) -> Vec<f64> {
        unsafe {
            let r = match buffer {
                Some(b) => self.buffers.get(b).and_then(|b| b.GetBuffered().ok()),
                None => self.inner.engine.GetBuffered().ok(),
            };
            let Some(r) = r else { return Vec::new() };
            let one = |i| Some([r.GetStart(i).ok()?, r.GetEnd(i).ok()?]);
            (0..r.GetLength()).filter_map(one).flatten().collect()
        }
    }

    pub fn add(&mut self, kind: &str) -> Option<usize> {
        let n = self.buffers.len();
        let ear = BufferEar(self.hear.clone(), on::BUFFER + 10 * n as u32);
        let ear: IMFSourceBufferNotify = ear.into();
        let b = unsafe { self.source.as_ref()?.AddSourceBuffer(&kind.into(), &ear) };
        self.buffers.push(b.ok()?);
        Some(n)
    }

    pub fn append(&self, b: usize, data: &[u8]) -> bool {
        self.buffers
            .get(b)
            .is_some_and(|b| unsafe { b.Append(data) }.is_ok())
    }

    pub fn buffer(&self, b: usize, what: &str, x: f64, y: f64) -> bool {
        let Some(b) = self.buffers.get(b) else {
            return false;
        };
        unsafe {
            match what {
                "abort" => b.Abort(),
                "remove" => b.Remove(x, y),
                "offset" => b.SetTimeStampOffset(x),
                "start" => b.SetAppendWindowStart(x),
                "end" => b.SetAppendWindowEnd(x),
                "drop" => match &self.source {
                    Some(s) => s.RemoveSourceBuffer(b),
                    None => Ok(()),
                },
                _ => Ok(()),
            }
        }
        .is_ok()
    }

    pub fn length(&self, seconds: f64) {
        if let Some(s) = &self.source {
            let _ = unsafe { s.SetDuration(seconds) };
        }
    }

    /// Nothing more will come, or it is broken.
    pub fn end(&self, broken: bool) {
        let why = if broken {
            MF_MSE_ERROR_DECODE
        } else {
            MF_MSE_ERROR_NOERROR
        };
        if let Some(s) = &self.source {
            let _ = unsafe { s.SetEndOfStream(why) };
        }
    }
}

/// Take frames to the screen while there are any.
fn frames(i: &Inner, film: u64, show: &Show) -> Result<()> {
    let e = &i.engine;
    let images: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_ALL)? };
    let mut last = -1;
    let mut space: Option<((u32, u32), IWICBitmap)> = None;
    while !i.stop.load(Ordering::Relaxed) {
        let calm = !i.seen.load(Ordering::Relaxed) || unsafe { e.IsPaused() }.as_bool();
        std::thread::sleep(Duration::from_millis(if calm { 50 } else { 8 }));
        if !i.seen.load(Ordering::Relaxed) || is_away(film) {
            continue;
        }
        unsafe {
            if e.GetReadyState() < 2 || !e.HasVideo().as_bool() {
                continue;
            }
            let (mut w, mut h) = (0, 0);
            e.GetNativeVideoSize(Some(&mut w), Some(&mut h))?;
            if w == 0 || h == 0 {
                continue;
            }
            let at = e.OnVideoStreamTick().unwrap_or(last);
            if at == last && !(last >= 0 && i.again.swap(false, Ordering::Relaxed)) {
                continue;
            }
            last = at;
            // No more pixels than the screen can show.
            let on = [&i.width, &i.height].map(|v| v.load(Ordering::Relaxed) as f32 * 1.5);
            let k = match on {
                [x, y] if x >= 1.0 && y >= 1.0 => (x / w as f32).max(y / h as f32),
                _ => 1.0,
            };
            let k = k.min(1920.0 / w as f32).min(1.0);
            let to = |v: u32| ((v as f32 * k) as u32).max(2);
            let size = (to(w), to(h));
            if space.as_ref().is_none_or(|s| s.0 != size) {
                let f = &GUID_WICPixelFormat32bppBGR;
                let b = images.CreateBitmap(size.0, size.1, f, WICBitmapCacheOnDemand)?;
                space = Some((size, b));
            }
            let Some((_, b)) = &space else { continue };
            let all = RECT {
                left: 0,
                top: 0,
                right: size.0 as i32,
                bottom: size.1 as i32,
            };
            if e.TransferVideoFrame(b, None, &all, None).is_err() {
                continue;
            }
            let mut pixels = vec![0; size.0 as usize * size.1 as usize * 4];
            b.CopyPixels(std::ptr::null(), size.0 * 4, &mut pixels)?;
            for p in pixels.as_chunks_mut::<4>().0 {
                p.swap(0, 2);
                p[3] = 255;
            }
            sent(film);
            show(Picture {
                w,
                h,
                size,
                pixels,
                id: 0,
            });
        }
    }
    shown(film);
    Ok(())
}
