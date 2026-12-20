//! Puts finished frames on the screen. Windows may compose the desktop in the
//! middle of copying pixels to a window, so there the frame goes through a
//! swap chain, which changes all pixels at once.
use super::*;
use std::ops::{Deref, DerefMut};

type Soft = softbuffer::Surface<Arc<Native>, Arc<Native>>;

/// Shared by all windows of the viewer.
#[derive(Clone, Default)]
pub struct Graphics {
    #[cfg(windows)]
    gpu: std::rc::Rc<std::cell::RefCell<Option<flip::Gpu>>>,
}

pub enum Screen {
    #[cfg(windows)]
    Flip(flip::Chain),
    Soft(Soft),
}
impl Screen {
    pub fn new(window: &Arc<Native>, graphics: &Graphics) -> io::Result<Self> {
        #[cfg(windows)]
        if let Some(chain) = flip::Chain::new(window, graphics) {
            return Ok(Self::Flip(chain));
        }
        let _ = graphics;
        let ctx = softbuffer::Context::new(window.clone()).map_err(describe)?;
        let surface = softbuffer::Surface::new(&ctx, window.clone()).map_err(describe)?;
        Ok(Self::Soft(surface))
    }

    pub fn frame(&mut self, width: NonZeroU32, height: NonZeroU32) -> io::Result<Frame<'_>> {
        match self {
            #[cfg(windows)]
            Self::Flip(chain) => {
                chain.resize(width.get(), height.get());
                Ok(Frame::Flip(chain))
            }
            Self::Soft(surface) => {
                surface.resize(width, height).map_err(describe)?;
                Ok(Frame::Soft(surface.buffer_mut().map_err(describe)?))
            }
        }
    }
}

/// The pixels of a window, to change and then present.
pub enum Frame<'a> {
    #[cfg(windows)]
    Flip(&'a mut flip::Chain),
    Soft(softbuffer::Buffer<'a, Arc<Native>, Arc<Native>>),
}
impl Frame<'_> {
    /// Whether this still holds what was presented last.
    pub fn retained(&self) -> bool {
        match self {
            #[cfg(windows)]
            Self::Flip(chain) => chain.retained(),
            Self::Soft(buffer) => buffer.age() == 1,
        }
    }

    /// Without a list of changes, everything may have changed.
    pub fn present(self, damage: Option<&[softbuffer::Rect]>) -> io::Result<()> {
        match (self, damage) {
            #[cfg(windows)]
            (Self::Flip(chain), damage) => chain.present(damage),
            (Self::Soft(buffer), Some(damage)) => {
                buffer.present_with_damage(damage).map_err(describe)
            }
            (Self::Soft(buffer), None) => buffer.present().map_err(describe),
        }
    }
}
impl Deref for Frame<'_> {
    type Target = [u32];
    fn deref(&self) -> &[u32] {
        match self {
            #[cfg(windows)]
            Self::Flip(chain) => &chain.pixels,
            Self::Soft(buffer) => buffer,
        }
    }
}
impl DerefMut for Frame<'_> {
    fn deref_mut(&mut self) -> &mut [u32] {
        match self {
            #[cfg(windows)]
            Self::Flip(chain) => &mut chain.pixels,
            Self::Soft(buffer) => buffer,
        }
    }
}

#[cfg(windows)]
mod flip {
    use super::*;
    use windows::{
        Win32::{
            Foundation::{HMODULE, HWND},
            Graphics::{
                Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP},
                Direct3D11::*,
                Dxgi::{Common::*, *},
            },
        },
        core::{Error, HRESULT, Interface, Result},
    };
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    type CreateDevice = unsafe extern "system" fn(
        adapter: *mut c_void,
        driver: D3D_DRIVER_TYPE,
        software: HMODULE,
        flags: D3D11_CREATE_DEVICE_FLAG,
        levels: *const c_void,
        level_count: u32,
        sdk: u32,
        device: *mut Option<ID3D11Device>,
        level: *mut c_void,
        context: *mut Option<ID3D11DeviceContext>,
    ) -> HRESULT;
    use std::ffi::c_void;

    #[derive(Clone)]
    pub struct Gpu {
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        factory: IDXGIFactory2,
    }
    impl Gpu {
        // Loaded on first use. The editor shares this executable and must not
        // load graphics drivers.
        fn new() -> Option<Self> {
            let name = windows_sys::core::w!("d3d11.dll");
            // SAFETY: a system library that stays loaded, and the documented
            // signature of its function.
            let create: CreateDevice = unsafe {
                let dll = LoadLibraryExW(name, std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
                if dll.is_null() {
                    return None;
                }
                std::mem::transmute(GetProcAddress(dll, c"D3D11CreateDevice".as_ptr().cast())?)
            };
            [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP]
                .into_iter()
                .find_map(|driver| Self::open(create, driver).ok())
        }

        fn open(create: CreateDevice, driver: D3D_DRIVER_TYPE) -> Result<Self> {
            let (mut device, mut context) = (None, None);
            // SAFETY: the out pointers are valid, and the viewer uses the
            // device on one thread only.
            unsafe {
                create(
                    std::ptr::null_mut(),
                    driver,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_SINGLETHREADED,
                    std::ptr::null(),
                    0,
                    D3D11_SDK_VERSION,
                    &mut device,
                    std::ptr::null_mut(),
                    &mut context,
                )
                .ok()?;
                let device = device.ok_or_else(Error::empty)?;
                let adapter = device.cast::<IDXGIDevice>()?.GetAdapter()?;
                Ok(Self {
                    context: context.ok_or_else(Error::empty)?,
                    factory: adapter.GetParent()?,
                    device,
                })
            }
        }
    }

    impl Graphics {
        // The shared device, or a new one if that is the one that was lost.
        fn gpu(&self, lost: Option<&Gpu>) -> Option<Gpu> {
            let mut shared = self.gpu.borrow_mut();
            if let (Some(gpu), Some(lost)) = (&*shared, lost)
                && gpu.device == lost.device
            {
                *shared = None;
            }
            if shared.is_none() {
                *shared = Gpu::new();
            }
            shared.clone()
        }
    }

    struct Live {
        gpu: Gpu,
        chain: IDXGISwapChain1,
        size: (u32, u32),
        // The last frame. The buffers of the chain take turns, so each one
        // misses the changes of the frame before.
        canvas: Option<ID3D11Texture2D>,
    }
    impl Live {
        fn new(gpu: Gpu, hwnd: HWND) -> Result<Self> {
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: 1,
                Height: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_NONE,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                ..Default::default()
            };
            // SAFETY: a live window that has no other swap chain.
            let chain = unsafe {
                let chain =
                    gpu.factory
                        .CreateSwapChainForHwnd(&gpu.device, hwnd, &desc, None, None)?;
                // Alt+Enter belongs to the remote application.
                gpu.factory.MakeWindowAssociation(
                    hwnd,
                    DXGI_MWA_NO_ALT_ENTER | DXGI_MWA_NO_WINDOW_CHANGES,
                )?;
                chain
            };
            Ok(Self {
                gpu,
                chain,
                size: (1, 1),
                canvas: None,
            })
        }

        fn show(
            &mut self,
            (w, h): (u32, u32),
            pixels: &[u32],
            damage: Option<&[softbuffer::Rect]>,
        ) -> Result<()> {
            assert!(pixels.len() >= w as usize * h as usize);
            if self.size != (w, h) {
                self.canvas = None;
                // SAFETY: nothing refers to the old buffers between frames.
                unsafe {
                    self.chain.ResizeBuffers(
                        0,
                        w,
                        h,
                        DXGI_FORMAT_UNKNOWN,
                        DXGI_SWAP_CHAIN_FLAG(0),
                    )?;
                }
                self.size = (w, h);
            }
            let full = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: w,
                bottom: h,
                back: 1,
            };
            let mut boxes = vec![full];
            if let (Some(_), Some(damage)) = (&self.canvas, damage) {
                boxes.clear();
                boxes.extend(damage.iter().map(|a| D3D11_BOX {
                    left: a.x.min(w),
                    top: a.y.min(h),
                    right: (a.x + a.width.get()).min(w),
                    bottom: (a.y + a.height.get()).min(h),
                    ..full
                }));
            }
            if self.canvas.is_none() {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    ..Default::default()
                };
                // SAFETY: a valid description and out pointer.
                unsafe {
                    self.gpu
                        .device
                        .CreateTexture2D(&desc, None, Some(&mut self.canvas))?;
                }
            }
            let canvas = self.canvas.as_ref().ok_or_else(Error::empty)?;
            for b in boxes
                .iter()
                .filter(|b| b.left < b.right && b.top < b.bottom)
            {
                let start = b.top as usize * w as usize + b.left as usize;
                // SAFETY: the box lies inside the canvas and the pixels,
                // which have the same size.
                unsafe {
                    self.gpu.context.UpdateSubresource(
                        canvas,
                        0,
                        Some(b),
                        pixels[start..].as_ptr().cast(),
                        w * 4,
                        0,
                    );
                }
            }
            // SAFETY: both textures have the same size and format. Without
            // waiting, a newer frame replaces one that was not shown yet.
            unsafe {
                let buffer: ID3D11Texture2D = self.chain.GetBuffer(0)?;
                self.gpu.context.CopyResource(&buffer, canvas);
                self.chain.Present(0, DXGI_PRESENT(0)).ok()
            }
        }
    }

    pub struct Chain {
        live: Option<Live>,
        graphics: Graphics,
        size: (u32, u32),
        pub pixels: Vec<u32>,
        // Keeps the handle valid.
        window: Arc<Native>,
    }
    impl Chain {
        pub fn new(window: &Arc<Native>, graphics: &Graphics) -> Option<Self> {
            let live = Live::new(graphics.gpu(None)?, handle(window)?).ok()?;
            Some(Self {
                live: Some(live),
                graphics: graphics.clone(),
                size: (0, 0),
                pixels: vec![],
                window: window.clone(),
            })
        }

        pub fn resize(&mut self, w: u32, h: u32) {
            if self.size != (w, h) {
                self.size = (w, h);
                self.pixels.clear();
                self.pixels.resize(w as usize * h as usize, 0);
            }
        }

        pub fn retained(&self) -> bool {
            self.live
                .as_ref()
                .is_some_and(|l| l.size == self.size && l.canvas.is_some())
        }

        pub fn present(&mut self, damage: Option<&[softbuffer::Rect]>) -> io::Result<()> {
            let mut lost = None;
            if let Some(live) = &mut self.live {
                if live.show(self.size, &self.pixels, damage).is_ok() {
                    return Ok(());
                }
                lost = Some(live.gpu.clone());
            }
            // The driver was updated or restarted. A window can only have one
            // chain, so the old one has to go first.
            self.live = None;
            if let Some(gpu) = &lost {
                // SAFETY: plain calls that finish releasing the old chain.
                unsafe {
                    gpu.context.ClearState();
                    gpu.context.Flush();
                }
            }
            let gone = || io::Error::other("Lost the graphics device");
            let gpu = self.graphics.gpu(lost.as_ref()).ok_or_else(gone)?;
            let hwnd = handle(&self.window).ok_or_else(gone)?;
            let mut live = Live::new(gpu, hwnd).map_err(describe)?;
            live.show(self.size, &self.pixels, None).map_err(describe)?;
            self.live = Some(live);
            Ok(())
        }
    }

    fn handle(window: &Native) -> Option<HWND> {
        match window.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(raw) => Some(HWND(raw.hwnd.get() as _)),
            _ => None,
        }
    }
}
