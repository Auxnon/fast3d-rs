//! Drawn images loaded into TMEM: written back to memory, and the list walked again
//! (`render::write_back`).

use super::{headless_renderer, store_pixels, TargetId};
use crate::hle::mem::{Command, GbiDataFormat, Matrix, MemoryError};
use crate::{Diagnostic, Hardware, Microcode, Rdram, RdramImage, Renderer};
use n64_gbi::encode::*;
use std::borrow::Cow;
use std::cell::RefCell;

const A: u32 = 0x10000;
const B: u32 = 0x20000;
const C: u32 = 0x30000;
const RED: u32 = 0xF801_F801;
const GREEN: u32 = 0x07C1_07C1;
const BLACK: u32 = 0x0001_0001;

/// Memory the renderer may write to.
struct Memory(RefCell<Vec<u8>>);

struct View<'a>(&'a Memory);

impl View<'_> {
    fn image<R>(&self, read: impl FnOnce(RdramImage<'_>) -> R) -> R {
        read(RdramImage::new(&self.0 .0.borrow()))
    }
}

impl Hardware for Memory {
    fn rdram(&self) -> impl Rdram + '_ {
        View(self)
    }
}

impl Rdram for View<'_> {
    fn set_segment(&mut self, _: u32, _: u64) {}
    fn resolve(&self, address: u64) -> Result<u64, MemoryError> {
        self.image(|m| m.resolve(address))
    }
    fn resolve_masked(&self, address: u64) -> Result<u64, MemoryError> {
        self.image(|m| m.resolve_masked(address))
    }
    fn read_command(&self, address: u64) -> Result<Command, MemoryError> {
        self.image(|m| m.read_command(address))
    }
    fn command_stride(&self) -> u64 {
        8
    }
    fn in_bounds(&self, address: u64, length: u64) -> bool {
        self.image(|m| m.in_bounds(address, length))
    }
    fn read_u8(&self, address: u64) -> Result<u8, MemoryError> {
        self.image(|m| m.read_u8(address))
    }
    fn read_i8(&self, address: u64) -> Result<i8, MemoryError> {
        self.image(|m| m.read_i8(address))
    }
    fn read_i16(&self, address: u64) -> Result<i16, MemoryError> {
        self.image(|m| m.read_i16(address))
    }
    fn read_u16(&self, address: u64) -> Result<u16, MemoryError> {
        self.image(|m| m.read_u16(address))
    }
    fn read_bytes(&self, address: u64, length: usize) -> Result<Cow<'_, [u8]>, MemoryError> {
        self.image(|m| Ok(Cow::Owned(m.read_bytes(address, length)?.into_owned())))
    }
    fn read_matrix(&self, address: u64, format: GbiDataFormat) -> Result<Matrix, MemoryError> {
        self.image(|m| m.read_matrix(address, format))
    }
    fn is_rdram_image(&self) -> bool {
        true
    }
    fn write_bytes(&self, address: u64, bytes: &[u8]) -> Result<(), MemoryError> {
        self.0 .0.borrow_mut()[address as usize..][..bytes.len()].copy_from_slice(bytes);
        Ok(())
    }
}

impl Memory {
    fn new() -> Self {
        Self(RefCell::new(vec![0; 0x40000]))
    }

    fn pixel(&self, image: u32) -> u16 {
        let at = image as usize;
        u16::from_be_bytes(self.0.borrow()[at..at + 2].try_into().unwrap())
    }

    /// Draws `lists` as one task.
    fn draw(&self, renderer: &mut Renderer, lists: &[Vec<(u32, u32)>]) -> Vec<Diagnostic> {
        let bytes: Vec<u8> = lists
            .iter()
            .flatten()
            .chain([&gsp_enddl()])
            .flat_map(|(w0, w1)| [w0.to_be_bytes(), w1.to_be_bytes()])
            .flatten()
            .collect();
        self.0.borrow_mut()[..bytes.len()].copy_from_slice(&bytes);
        let mut diags = Vec::new();
        renderer.process_dl(self, 0, Microcode::F3dex2, &mut diags);
        diags
    }
}

/// 64x16 RGBA16 pixels.
fn target(image: u32) -> [(u32, u32); 2] {
    [
        gdp_set_color_image(0, 2, 64, image),
        gdp_set_scissor(0, 0, 0, 256, 64),
    ]
}

fn fill(image: u32, color: u32) -> Vec<(u32, u32)> {
    let mut list = target(image).to_vec();
    list.extend([
        gdp_set_cycle_type(3),
        gdp_set_fill_color(color),
        gdp_fill_rectangle(0, 0, 252, 60),
    ]);
    list
}

/// Blends `rgba` over the image.
fn blend(image: u32, rgba: u32) -> Vec<(u32, u32)> {
    let color = CcPass {
        a: 15,
        b: 15,
        c: ZERO_C,
        d: 3,
    };
    let alpha = CcPass {
        a: ZERO_A,
        b: ZERO_A,
        c: ZERO_A,
        d: 3,
    };
    let mut list = target(image).to_vec();
    list.extend([
        gdp_set_cycle_type(0),
        gdp_set_combine_lerp(color, alpha, color, alpha),
        // G_RM_XLU_SURF, G_RM_XLU_SURF2
        gdp_set_render_mode(0x0040_4240, 0x0010_4240),
        gdp_set_prim_color(0, 0, rgba),
        gdp_fill_rectangle(0, 0, 256, 64),
    ]);
    list
}

fn load(image: u32) -> [(u32, u32); 4] {
    [
        gdp_set_texture_image(0, 2, 64, image),
        gdp_set_tile(0, 2, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0),
        (0xF400_0000, (63 << 14) | (15 << 2)),
        gdp_set_tile_size(0, 0, 0, 63 << 2, 15 << 2),
    ]
}

/// Copies `from` to `to` through TMEM.
fn copy(from: u32, to: u32) -> Vec<(u32, u32)> {
    let mut list = target(to).to_vec();
    list.extend(load(from));
    list.extend([gdp_set_cycle_type(2), gdp_set_render_mode(0, 0)]);
    list.extend(gsp_texture_rectangle(
        0,
        0,
        63 << 2,
        15 << 2,
        0,
        0,
        0,
        4096,
        1024,
        false,
    ));
    list
}

fn shown(renderer: &mut Renderer, image: u32) -> [u8; 3] {
    store_pixels(renderer, image.into())[..3]
        .try_into()
        .unwrap()
}

#[test]
fn an_image_is_copied_as_the_same_task_left_it_each_time() {
    let mut renderer = headless_renderer();
    let memory = Memory::new();
    let diags = memory.draw(
        &mut renderer,
        &[fill(A, RED), copy(A, B), fill(A, GREEN), copy(A, C)],
    );
    assert_eq!(diags, []);
    assert_eq!(shown(&mut renderer, B), [255, 0, 0]);
    assert_eq!(shown(&mut renderer, C), [0, 255, 0]);
    assert_eq!(memory.pixel(A), GREEN as u16);
}

#[test]
fn what_is_drawn_before_a_load_is_drawn_once_and_stays_covered() {
    let mut renderer = headless_renderer();
    let memory = Memory::new();
    // 96/255 of white over black, which would be lighter if it were blended twice.
    let diags = memory.draw(
        &mut renderer,
        &[fill(A, BLACK), blend(A, 0xFFFF_FF60), copy(A, B)],
    );
    assert_eq!(diags, []);
    // The alpha bit is the pixel's coverage, not the alpha it was blended with.
    let grey = 96 >> 3;
    assert_eq!(memory.pixel(A), grey << 11 | grey << 6 | grey << 1 | 1);
    let [r, g, b] = shown(&mut renderer, B);
    assert!(r == g && g == b && (96..=104).contains(&r), "{r} {g} {b}");
}

#[test]
fn later_tasks_read_a_written_image_from_memory_until_it_is_drawn_again() {
    let mut renderer = headless_renderer();
    let memory = Memory::new();
    assert_eq!(memory.draw(&mut renderer, &[fill(A, RED), copy(A, B)]), []);
    // The game changes the pixels itself.
    let green = GREEN.to_be_bytes().repeat(64 * 16 / 2);
    memory.0.borrow_mut()[A as usize..][..green.len()].copy_from_slice(&green);
    assert_eq!(memory.draw(&mut renderer, &[copy(A, B)]), []);
    assert_eq!(shown(&mut renderer, B), [0, 255, 0]);

    assert_eq!(memory.draw(&mut renderer, &[fill(A, RED)]), []);
    assert_eq!(memory.draw(&mut renderer, &[copy(A, B)]), []);
    assert_eq!(shown(&mut renderer, B), [255, 0, 0]);
}

#[test]
fn an_image_can_be_written_back_without_a_load() {
    let mut renderer = headless_renderer();
    let memory = Memory::new();
    memory.draw(&mut renderer, &[fill(A, RED), fill(B, GREEN)]);
    assert!(renderer.write_back_image(&memory, A.into()));
    assert_eq!((memory.pixel(A), memory.pixel(B)), (RED as u16, 0));
    // It is memory's now: what the game puts there isn't written over.
    assert!(!renderer.write_back_image(&memory, A.into()));
    memory.0.borrow_mut()[A as usize..][..64 * 16 * 2].fill(0xFF);
    assert_eq!(memory.draw(&mut renderer, &[copy(A, C)]), []);
    assert_eq!(shown(&mut renderer, C), [255, 255, 255]);
}

#[test]
fn a_task_that_ends_with_a_load_still_shows_what_it_drew() {
    let mut renderer = headless_renderer();
    let memory = Memory::new();
    memory.draw(&mut renderer, &[fill(C, GREEN)]);
    let mut list = fill(A, RED);
    // Switches to an image it draws nothing into.
    list.extend(target(B));
    list.extend(load(A));
    assert_eq!(memory.draw(&mut renderer, &[list]), []);
    assert_eq!(renderer.last_scanout_addr, Some(TargetId::Guest(A.into())));
}

#[test]
fn an_image_still_being_drawn_cant_be_loaded() {
    let mut renderer = headless_renderer();
    let memory = Memory::new();
    let diags = memory.draw(&mut renderer, &[fill(A, RED), load(A).to_vec()]);
    assert_eq!(
        diags.iter().map(|d| d.kind).collect::<Vec<_>>(),
        [crate::DiagKind::UnsupportedFramebufferAccess {
            address: A.into(),
            reason: crate::FramebufferAccess::TextureLoad,
        }]
    );
    assert_eq!(shown(&mut renderer, A), [255, 0, 0]);
}

#[test]
fn a_tile_that_was_never_set_up_draws() {
    let mut renderer = headless_renderer();
    let memory = Memory::new();
    let mut list = fill(B, RED);
    list.extend([gdp_set_cycle_type(2)]);
    list.extend(gsp_texture_rectangle(
        0, 0, 252, 60, 5, 0, 0, 4096, 1024, false,
    ));
    assert_eq!(memory.draw(&mut renderer, &[list]), []);
    assert_eq!(shown(&mut renderer, B), [0, 0, 0]);
}
