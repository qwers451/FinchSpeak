//! Desktop Duplication, including rotated monitors. Reopen after any capture error.
use crate::{PixelFormat, RawFrame};
use windows::Win32::Foundation::{E_FAIL, HMODULE};
use windows::Win32::Graphics::{
    Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
    Direct3D11::*,
    Dxgi::{Common::*, *},
};
use windows::core::{Error, Interface, Result as WinResult};

/// A single output and its reusable GPU readback texture.
pub struct DesktopDuplication {
    output: IDXGIOutputDuplication,
    context: ID3D11DeviceContext,
    staging: ID3D11Texture2D,
    /// Size of the duplicated texture, which never is rotated.
    width: u32,
    height: u32,
    turn: Turn,
    pointer: Pointer,
}

/// How the desktop is turned against the panel, clockwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Turn {
    None,
    Quarter,
    Half,
    ThreeQuarters,
}

impl Turn {
    fn new(rotation: DXGI_MODE_ROTATION) -> Self {
        match rotation {
            DXGI_MODE_ROTATION_ROTATE90 => Self::Quarter,
            DXGI_MODE_ROTATION_ROTATE180 => Self::Half,
            DXGI_MODE_ROTATION_ROTATE270 => Self::ThreeQuarters,
            _ => Self::None,
        }
    }

    fn swaps_sides(self) -> bool {
        matches!(self, Self::Quarter | Self::ThreeQuarters)
    }
}

/// Turn the panel's picture into the desktop as people see it. Returns the new size as well.
fn turned(pixels: Vec<u8>, width: usize, height: usize, turn: Turn) -> (Vec<u8>, usize, usize) {
    if turn == Turn::None { return (pixels, width, height); }
    let source = pixels.as_chunks::<4>().0;
    let (w, h) = if turn.swaps_sides() { (height, width) } else { (width, height) };
    let mut out = vec![0; pixels.len()];
    for (y, row) in out.chunks_exact_mut(w * 4).enumerate() {
        for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            // Where this desktop pixel lies in the panel's picture.
            let (sx, sy) = match turn {
                Turn::Quarter => (y, height - 1 - x),
                Turn::Half => (width - 1 - x, height - 1 - y),
                Turn::ThreeQuarters => (width - 1 - y, x),
                Turn::None => (x, y),
            };
            *pixel = source[sy * width + sx];
        }
    }
    (out, w, h)
}

fn find_output(id: u32) -> WinResult<(IDXGIAdapter1, IDXGIOutput1)> {
    // Match the same HMONITOR truncation as WGC, including on hybrid GPUs.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        for i in 0.. {
            let adapter = factory.EnumAdapters1(i)?;
            for j in 0.. {
                let output = match adapter.EnumOutputs(j) {
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                    result => result?,
                };
                let desc = output.GetDesc()?;
                if desc.AttachedToDesktop.as_bool() && desc.Monitor.0 as usize as u32 == id {
                    return Ok((adapter, output.cast()?));
                }
            }
        }
        unreachable!()
    }
}

impl DesktopDuplication {
    /// Open a monitor by its ID from `list_monitors`.
    pub fn open(monitor_id: u32) -> Result<Self, String> {
        Self::connect(monitor_id).map_err(|e| format!("DXGI monitor {monitor_id}: {e}"))
    }

    fn connect(id: u32) -> WinResult<Self> {
        let (adapter, output) = find_output(id)?;
        unsafe {
            let (mut device, mut context) = (None, None);
            // A specific adapter requires UNKNOWN. DuplicateOutput requires the
            // device to belong to the adapter driving the selected monitor.
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let device = device.ok_or_else(|| Error::from_hresult(E_FAIL))?;
            let context = context.ok_or_else(|| Error::from_hresult(E_FAIL))?;
            let output_desktop = output.GetDesc()?;
            let rotation = output_desktop.Rotation;
            let output = output.DuplicateOutput(&device)?;
            let desc = output.GetDesc();
            let mode = desc.ModeDesc;
            let effective_rotation = if desc.Rotation == DXGI_MODE_ROTATION_UNSPECIFIED {
                rotation
            } else {
                desc.Rotation
            };
            let turn = Turn::new(effective_rotation);
            // The mode is described the way the desktop is seen, the texture the way the panel is
            // built. The longer side tells which one this driver reports.
            let area = output_desktop.DesktopCoordinates;
            let desktop_is_tall = area.bottom - area.top > area.right - area.left;
            let (texture_width, texture_height) =
                if turn.swaps_sides() && (mode.Height > mode.Width) == desktop_is_tall {
                    (mode.Height, mode.Width)
                } else {
                    (mode.Width, mode.Height)
                };
            // DuplicateOutput supplies BGRA textures even if the desktop mode
            // reports another format (e.g. RGBA). Verify before CopyResource.
            let mut staging = None;
            device.CreateTexture2D(
                &D3D11_TEXTURE2D_DESC {
                    Width: texture_width,
                    Height: texture_height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_STAGING,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    ..Default::default()
                },
                None,
                Some(&mut staging),
            )?;
            Ok(Self {
                output,
                context,
                staging: staging.ok_or_else(|| Error::from_hresult(E_FAIL))?,
                width: texture_width,
                height: texture_height,
                turn,
                pointer: Pointer::default(),
            })
        }
    }

    /// Wait for a desktop or pointer update. Only a timeout produces `None`.
    pub fn poll(&mut self, timeout_ms: u32) -> Result<Option<RawFrame>, String> {
        self.acquire(timeout_ms)
            .map_err(|e| format!("DXGI capture: {e}"))
    }

    fn acquire(&mut self, timeout_ms: u32) -> WinResult<Option<RawFrame>> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        unsafe {
            match self
                .output
                .AcquireNextFrame(timeout_ms, &mut info, &mut resource)
            {
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
                result => result?,
            }
            let mut frame = Acquired(Some(&self.output));
            self.pointer.update(&self.output, &info)?;
            let texture: ID3D11Texture2D = resource
                .ok_or_else(|| Error::from_hresult(E_FAIL))?
                .cast()?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            if desc.Width != self.width
                || desc.Height != self.height
                || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
            {
                return Err(Error::new(
                    DXGI_ERROR_UNSUPPORTED,
                    format!(
                        "Unexpected DXGI texture {}x{} {:?}",
                        desc.Width, desc.Height, desc.Format
                    ),
                ));
            }
            self.context.CopyResource(&self.staging, &texture);
            frame.0.take();
            self.output.ReleaseFrame()?;

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let guard = Mapped(&self.context, &self.staging);
            let data = read_bgra(
                mapped.pData.cast(),
                mapped.RowPitch as usize,
                self.width,
                self.height,
            )?;
            drop(guard);
            // The pointer is reported in desktop coordinates, so turn the picture first.
            let (mut data, width, height) = turned(data, self.width as usize, self.height as usize, self.turn);
            self.pointer.draw(&mut data, width, height);
            Ok(Some(RawFrame::new(
                width as u32,
                height as u32,
                PixelFormat::Bgra,
                data.into(),
            )))
        }
    }
}

// Release on early returns as well as on success.
struct Acquired<'a>(Option<&'a IDXGIOutputDuplication>);
impl Drop for Acquired<'_> {
    fn drop(&mut self) {
        if let Some(output) = self.0 {
            unsafe {
                let _ = output.ReleaseFrame();
            }
        }
    }
}
struct Mapped<'a>(&'a ID3D11DeviceContext, &'a ID3D11Texture2D);
impl Drop for Mapped<'_> {
    fn drop(&mut self) {
        unsafe { self.0.Unmap(self.1, 0) }
    }
}

/// Safety: src must reference a live mapped BGRA texture of the given dimensions.
unsafe fn read_bgra(src: *const u8, pitch: usize, width: u32, height: u32) -> WinResult<Vec<u8>> {
    let row = width as usize * 4;
    let height = height as usize;
    if src.is_null()
        || pitch < row
        || row == 0
        || height == 0
        || pitch > isize::MAX as usize / height
    {
        return Err(Error::new(E_FAIL, "Invalid DXGI readback layout"));
    }
    if row == pitch {
        return Ok(unsafe { std::slice::from_raw_parts(src, row * height) }.to_vec());
    }
    let mut pixels = Vec::with_capacity(row * height);
    for y in 0..height {
        // Padding can be uninitialized, so only expose each row's pixel bytes.
        pixels.extend_from_slice(unsafe { std::slice::from_raw_parts(src.add(y * pitch), row) });
    }
    Ok(pixels)
}

// Drivers may embed the cursor or report its position and shape independently.
#[derive(Default)]
struct Pointer {
    position: DXGI_OUTDUPL_POINTER_POSITION,
    shape: DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    data: Vec<u8>,
}
impl Pointer {
    fn update(
        &mut self,
        output: &IDXGIOutputDuplication,
        info: &DXGI_OUTDUPL_FRAME_INFO,
    ) -> WinResult<()> {
        if info.LastMouseUpdateTime != 0 {
            self.position = info.PointerPosition;
        }
        if info.PointerShapeBufferSize != 0 {
            self.data.resize(info.PointerShapeBufferSize as usize, 0);
            let mut size = 0;
            unsafe {
                output.GetFramePointerShape(
                    info.PointerShapeBufferSize,
                    self.data.as_mut_ptr().cast(),
                    &mut size,
                    &mut self.shape,
                )?;
            }
            self.data.truncate(size as usize);
        }
        Ok(())
    }

    fn draw(&self, screen: &mut [u8], width: usize, height: usize) {
        if !self.position.Visible.as_bool() || self.data.is_empty() {
            return;
        }
        let kind = DXGI_OUTDUPL_POINTER_SHAPE_TYPE(self.shape.Type as i32);
        let mono = kind == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME;
        let pitch = self.shape.Pitch as usize;
        let rows = self.shape.Height as usize;
        let cols = self.shape.Width as usize;
        let row_bytes = if mono {
            cols.div_ceil(8)
        } else {
            cols.saturating_mul(4)
        };
        if pitch == 0 || pitch < row_bytes || rows > self.data.len() / pitch {
            return;
        }
        // Monochrome pointers store the AND mask above the XOR mask.
        let h = if mono { rows / 2 } else { rows };
        for y in 0..h {
            let dy = (i64::from(self.position.Position.y) + y as i64) as usize;
            if dy >= height {
                continue;
            }
            for x in 0..cols {
                let dx = (i64::from(self.position.Position.x) + x as i64) as usize;
                if dx >= width {
                    continue;
                }
                let offset = (dy * width + dx) * 4;
                let dst = &mut screen[offset..offset + 3];
                if mono {
                    let i = y * pitch + x / 8;
                    let bit = 0x80 >> (x % 8);
                    let and = if self.data[i] & bit != 0 { 255 } else { 0 };
                    let xor = if self.data[i + h * pitch] & bit != 0 {
                        255
                    } else {
                        0
                    };
                    for c in dst {
                        *c = (*c & and) ^ xor;
                    }
                } else {
                    let src = &self.data[y * pitch + x * 4..];
                    let a = u16::from(src[3]);
                    for (d, &s) in dst.iter_mut().zip(src) {
                        *d = match kind {
                            DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR if a != 0 => *d ^ s,
                            DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR => s,
                            DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR => {
                                ((u16::from(*d) * (255 - a) + u16::from(s) * a + 127) / 255) as u8
                            }
                            _ => *d,
                        };
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turned_panel_gives_an_upright_desktop() {
        // The panel shows 3x2 pixels: 1 2 3 / 4 5 6.
        let panel: Vec<u8> = (1..=6).flat_map(|n| [n, 0, 0, 255]).collect();
        let desktop = |turn| {
            let (data, w, h) = turned(panel.clone(), 3, 2, turn);
            (data.as_chunks::<4>().0.iter().map(|p| p[0]).collect::<Vec<_>>(), w, h)
        };
        assert_eq!(desktop(Turn::None), (vec![1, 2, 3, 4, 5, 6], 3, 2));
        assert_eq!(desktop(Turn::Quarter), (vec![4, 1, 5, 2, 6, 3], 2, 3));
        assert_eq!(desktop(Turn::Half), (vec![6, 5, 4, 3, 2, 1], 3, 2));
        assert_eq!(desktop(Turn::ThreeQuarters), (vec![3, 6, 2, 5, 1, 4], 2, 3));
    }

    #[test]
    fn padded_bgra_skips_padding_without_changing_channels() {
        let data = [1u8, 2, 3, 4, 99, 99, 99, 99, 5, 6, 7, 8];
        let frame = unsafe { read_bgra(data.as_ptr(), 8, 1, 2) }.unwrap();

        assert_eq!(&frame[..], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(unsafe { read_bgra(data.as_ptr(), 3, 1, 2) }.is_err());
    }

    #[test]
    #[ignore = "requires an interactive Windows desktop with a DXGI output"]
    fn captures_primary_monitor() {
        fn assert_send<T: Send>() {}
        assert_send::<DesktopDuplication>();
        let monitor = crate::list_monitors()
            .unwrap()
            .into_iter()
            .find(|m| m.is_primary)
            .unwrap();
        let mut session = DesktopDuplication::open(monitor.id).unwrap();
        let frame = session.poll(2000).unwrap().expect("first frame");
        assert_eq!(frame.format, PixelFormat::Bgra);
        assert_eq!((frame.width, frame.height), (monitor.width, monitor.height));

        assert_eq!(
            frame.data.len(),
            frame.width as usize * frame.height as usize * 4
        );
        session.poll(10).unwrap();
    }
    #[test]
    #[ignore = "opens a temporary fullscreen Direct3D 11 test surface"]
    fn exclusive_direct3d_picture_is_not_black() {
        check_direct3d(true, None);
    }

    #[test]
    #[ignore = "opens a temporary borderless Direct3D 11 test surface"]
    fn borderless_direct3d_picture_is_not_black() {
        check_direct3d(false, None);
    }

    #[test]
    #[ignore = "opens a temporary exclusive 4:3 Direct3D 11 test surface"]
    fn stretched_direct3d_4_3_picture_is_not_black() {
        check_direct3d(true, Some((1280, 960)));
    }

    #[test]
    #[ignore = "opens a temporary borderless 4:3 Direct3D 11 test surface"]
    fn stretched_direct3d_4_3_borderless_picture_is_not_black() {
        check_direct3d(false, Some((1280, 960)));
    }

    fn check_direct3d(exclusive: bool, render_size: Option<(u32, u32)>) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
        use windows::Win32::UI::WindowsAndMessaging::*;
        use windows::core::w;
        let monitor = crate::list_monitors()
            .unwrap()
            .into_iter()
            .find(|m| m.is_primary)
            .unwrap();
        struct Surface(HWND, Option<IDXGISwapChain>);
        impl Drop for Surface {
            fn drop(&mut self) {
                unsafe {
                    if let Some(chain) = self.1.take() {
                        let _ = chain.SetFullscreenState(false, None);
                    }
                    let _ = DestroyWindow(self.0);
                }
            }
        }
        // The test owns the window and restores the desktop even if an assertion fails.
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST,
                w!("STATIC"),
                w!("FinchSpeak DXGI test"),
                WS_POPUP | WS_VISIBLE,
                0,
                0,
                monitor.width as i32,
                monitor.height as i32,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let mut surface = Surface(hwnd, None);
            let mut device = None;
            let mut context = None;
            let (width, height) = render_size.unwrap_or((monitor.width, monitor.height));
            let desc = DXGI_SWAP_CHAIN_DESC {
                BufferDesc: DXGI_MODE_DESC {
                    Width: width,
                    Height: height,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    ..Default::default()
                },
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                OutputWindow: hwnd,
                Windowed: true.into(),
                SwapEffect: DXGI_SWAP_EFFECT_DISCARD,
                ..Default::default()
            };
            D3D11CreateDeviceAndSwapChain(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&desc),
                Some(&mut surface.1),
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .unwrap();
            let chain = surface.1.as_ref().unwrap();
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            if exclusive {
                let mut last = None;
                let retries = if std::env::var_os("FINCH_WAIT_FOR_FOCUS").is_some() {
                    150
                } else {
                    15
                };
                for _ in 0..retries {
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    let _ = chain.Present(1, DXGI_PRESENT(0));
                    match chain.SetFullscreenState(true, None) {
                        Ok(()) => {
                            last = None;
                            break;
                        }
                        Err(e) if e.code() == DXGI_ERROR_NOT_CURRENTLY_AVAILABLE => last = Some(e),
                        Err(e) => panic!("{e}"),
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                if let Some(error) = last {
                    panic!(
                        "Exclusive switch unavailable: {error}, foreground = {}",
                        GetForegroundWindow() == hwnd
                    );
                }
                let mut full = windows::core::BOOL::default();
                chain.GetFullscreenState(Some(&mut full), None).unwrap();
                assert!(full.as_bool());
            }
            let texture: ID3D11Texture2D = chain.GetBuffer(0).unwrap();
            let mut view = None;
            device
                .unwrap()
                .CreateRenderTargetView(&texture, None, Some(&mut view))
                .unwrap();
            let context = context.unwrap();
            let view = view.unwrap();
            let present = || {
                context.ClearRenderTargetView(&view, &[0.12, 0.46, 0.72, 1.0]);
                chain.Present(1, DXGI_PRESENT(0)).ok().unwrap();
            };
            present();
            let mut session = DesktopDuplication::open(monitor.id).unwrap();
            for _ in 0..15 {
                present();
                if let Some(frame) = session.poll(80).unwrap() {
                    let colors = frame
                        .data
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .step_by(101)
                        .filter(|p| p[0] > 145 && p[1] > 75 && p[2] < 80)
                        .count();
                    if colors > frame.width as usize * frame.height as usize / 202 {
                        return;
                    }
                }
            }
            panic!("fullscreen test surface not visible through DXGI");
        }
    }

    #[test]
    fn separate_cursor_clips_and_applies_dxgi_masks() {
        let mut cursor = Pointer::default();
        cursor.position.Visible = true.into();
        cursor.position.Position.x = -1;
        cursor.shape.Width = 2;
        cursor.shape.Height = 1;
        cursor.shape.Pitch = 8;
        cursor.shape.Type = DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32;
        cursor.data = vec![0, 0, 0, 0, 10, 20, 30, 255];
        let mut screen = [0, 0, 0, 255];
        cursor.draw(&mut screen, 1, 1);
        assert_eq!(screen, [10, 20, 30, 255]);
        cursor.shape.Type = DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32;
        cursor.draw(&mut screen, 1, 1);
        assert_eq!(screen, [0, 0, 0, 255]);
        cursor.shape.Type = DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32;
        cursor.shape.Pitch = 1;
        cursor.shape.Height = 2;
        cursor.data = vec![0x40, 0x40];
        cursor.draw(&mut screen, 1, 1);
        assert_eq!(screen, [255; 4]);
    }
}
