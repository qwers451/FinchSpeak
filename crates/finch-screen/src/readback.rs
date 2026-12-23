//! Copies captured GPU textures to memory through one staging texture that is kept between frames.
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::{Direct3D11::*, Dxgi::Common::*, Dxgi::DXGI_ERROR_UNSUPPORTED};
use windows::core::{Error, Result as WinResult};

#[derive(Default)]
pub struct Readback {
    staging: Option<(ID3D11Texture2D, u32, u32)>,
}

/// A frame on its way to the CPU; the GPU may still be copying it.
pub struct Copied<'a> {
    context: &'a ID3D11DeviceContext,
    staging: &'a ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
}

impl Readback {
    /// Start copying a BGRA `texture`. It may be released as soon as this returns.
    pub fn copy<'a>(&'a mut self, context: &'a ID3D11DeviceContext, texture: &ID3D11Texture2D) -> WinResult<Copied<'a>> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err(Error::new(DXGI_ERROR_UNSUPPORTED, format!("Unexpected texture format {:?}", desc.Format)));
        }
        let size = (desc.Width, desc.Height);
        if self.staging.as_ref().is_none_or(|(_, w, h)| (*w, *h) != size) {
            let mut staging = None;
            unsafe {
                texture.GetDevice()?.CreateTexture2D(
                    &D3D11_TEXTURE2D_DESC {
                        Width: size.0,
                        Height: size.1,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: desc.Format,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Usage: D3D11_USAGE_STAGING,
                        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                        ..Default::default()
                    },
                    None,
                    Some(&mut staging),
                )?;
            }
            self.staging = Some((staging.ok_or_else(|| Error::from_hresult(E_FAIL))?, size.0, size.1));
        }
        let Some((staging, width, height)) = &self.staging else { return Err(Error::from_hresult(E_FAIL)) };
        unsafe { context.CopyResource(staging, texture) };
        Ok(Copied { context, staging, width: *width, height: *height })
    }
}

impl Copied<'_> {
    /// The pixels without row padding.
    pub fn read(self) -> WinResult<Vec<u8>> {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            self.context.Map(self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let _guard = Mapped(self.context, self.staging);
            read_bgra(mapped.pData.cast(), mapped.RowPitch as usize, self.width, self.height)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padded_bgra_skips_padding_without_changing_channels() {
        let data = [1u8, 2, 3, 4, 99, 99, 99, 99, 5, 6, 7, 8];
        let frame = unsafe { read_bgra(data.as_ptr(), 8, 1, 2) }.unwrap();

        assert_eq!(&frame[..], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(unsafe { read_bgra(data.as_ptr(), 3, 1, 2) }.is_err());
    }
}
