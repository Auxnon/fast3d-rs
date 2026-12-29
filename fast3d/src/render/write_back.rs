//! Writing a drawn color image back to guest memory.
//!
//! Drawn images stay on the GPU. A game that later loads one into TMEM (Gauntlet Legends draws
//! its character select footer once and copies it to the screen every frame) needs it in guest
//! memory, where the RDP would have written it on hardware.

use super::framebuffers::targets::ImageDescriptor;
use super::SceneRenderer;

/// Resamples `pixels` (`width` × `height` RGBA8, rows `stride` bytes apart, drawn at a whole
/// multiple of the guest width) to `image`'s guest size, in its pixel format and byte order.
/// `None` for a format other than 16- or 32-bit RGBA.
pub(crate) fn to_guest(
    pixels: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    image: ImageDescriptor,
) -> Option<Vec<u8>> {
    let (guest_width, guest_height) = (image.layout.width, image.height);
    if image.layout.fmt != 0
        || !matches!(image.layout.siz, 2 | 3)
        || guest_width == 0
        || width < guest_width
        || height == 0
    {
        return None;
    }
    let scale = f64::from(width) / f64::from(guest_width);
    let source = |guest: u32, limit: u32| (((f64::from(guest) + 0.5) * scale) as u32).min(limit - 1);
    let bytes_per_pixel = if image.layout.siz == 2 { 2 } else { 4 };
    let mut out = Vec::with_capacity((guest_width * guest_height) as usize * bytes_per_pixel);
    for y in 0..guest_height {
        let row = source(y, height) as usize * stride;
        for x in 0..guest_width {
            let at = row + source(x, width) as usize * 4;
            let [r, g, b, a] = pixels[at..at + 4] else {
                unreachable!()
            };
            if image.layout.siz == 2 {
                let pixel = (u16::from(r >> 3) << 11)
                    | (u16::from(g >> 3) << 6)
                    | (u16::from(b >> 3) << 1)
                    | u16::from(a >= 0x80);
                out.extend_from_slice(&pixel.to_be_bytes());
            } else {
                out.extend_from_slice(&[r, g, b, a]);
            }
        }
    }
    Some(out)
}

impl SceneRenderer {
    /// The color image drawn at `image.address`, read back from the GPU (waiting for it) and
    /// converted by [`to_guest`]. `None` if there's no such image or it can't be converted, and
    /// always on the web, where the GPU can't be waited on.
    pub(crate) fn read_back_color(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        image: ImageDescriptor,
    ) -> Option<Vec<u8>> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (device, queue, image);
            None
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let framebuffer = self
                .framebuffers
                .get(&super::workload::TargetId::Guest(image.address))?;
            let texture = &framebuffer.color;
            let (width, height) = (texture.width(), texture.height());
            let stride = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("write-back"),
                size: u64::from(stride) * u64::from(height),
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("write-back"),
            });
            encoder.copy_texture_to_buffer(
                texture.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &buffer,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(stride),
                        rows_per_image: Some(height),
                    },
                },
                texture.size(),
            );
            queue.submit(Some(encoder.finish()));
            let slice = buffer.slice(..);
            let (tx, rx) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
            device.poll(wgpu::PollType::wait_indefinitely()).ok()?;
            rx.recv().ok()?.ok()?;
            let pixels = slice.get_mapped_range();
            to_guest(&pixels, width, height, stride as usize, image)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::framebuffers::ImageLayout;

    fn image(siz: u8, width: u32, height: u32) -> ImageDescriptor {
        ImageDescriptor {
            address: 0,
            layout: ImageLayout { width, fmt: 0, siz },
            height,
            generation: 1,
            depth: false,
        }
    }

    #[test]
    fn pixels_become_rgba5551_big_endian_at_guest_size() {
        // 4×2 drawn at 2× (8×4), rows padded to 40 bytes; each 2×2 block one color.
        let colors = [
            [0xFF, 0x00, 0x00, 0xFF],
            [0x00, 0xFF, 0x00, 0x7F],
            [0x00, 0x00, 0xFF, 0x80],
            [0x08, 0x10, 0x18, 0x00],
        ];
        let stride = 40;
        let mut pixels = vec![0u8; stride * 4];
        for y in 0..4 {
            for x in 0..8 {
                let color = colors[(x / 2 + y / 2 * 2) % 4];
                pixels[y * stride + x * 4..][..4].copy_from_slice(&color);
            }
        }
        let out = to_guest(&pixels, 8, 4, stride, image(2, 4, 2)).unwrap();
        let words: Vec<u16> = out
            .chunks(2)
            .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
            .collect();
        assert_eq!(
            words,
            [0xF801, 0x07C0, 0x003F, 0x0886, 0x003F, 0x0886, 0xF801, 0x07C0]
        );
    }

    #[test]
    fn rgba32_is_copied_and_other_formats_refused() {
        let pixels = [1, 2, 3, 4, 5, 6, 7, 8];
        assert_eq!(
            to_guest(&pixels, 2, 1, 8, image(3, 2, 1)).unwrap(),
            pixels
        );
        assert_eq!(to_guest(&pixels, 2, 1, 8, image(1, 2, 1)), None);
        let mut indexed = image(2, 2, 1);
        indexed.layout.fmt = 2;
        assert_eq!(to_guest(&pixels, 2, 1, 8, indexed), None);
    }
}
