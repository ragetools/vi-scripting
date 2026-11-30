//! The game's own viewports (build 1794606036). GET_SCREEN_COORD_FROM_WORLD_COORD projects with the game's
//! viewport; the render thread draws each frame with a copy of it, picked by its own slot of a table both
//! threads read. Reading that copy when the frame is presented puts what Draw places in the world on the frame
//! on screen, where the camera read at the script tick lags it.

use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic};

use super::read;

const BUILD: u32 = 1_794_606_036;
/// `lea rax, [slots]` in the viewport pick of the game's world-to-screen (game+0x29E3070).
const PICK_SLOTS: usize = 0x29E_30E6;
/// `lea rcx, [viewports]`, then `imul rax, rax, 730h`.
const PICK_VIEWPORTS: usize = 0x29E_3110;
const PICK_STRIDE: usize = 0x29E_3117;
/// `mov rcx, [game viewport holder]` in the projection the native ends in (game+0x51FCC50).
const PROJECT_HOLDER: usize = 0x51F_CC61;
/// `vmovd xmm0, [height]`, then `vpinsrd xmm0, xmm0, [width], 1`: the size the projection lands in.
const PROJECT_HEIGHT: usize = 0x4FA_0445;
const PROJECT_WIDTH: usize = 0x4FA_046C;
const VIEWPORT_SIZE: u64 = 0x730;
const VIEWPORTS: u64 = 4;
const UPDATE_SLOT: u64 = 0x58;
const RENDER_SLOT: u64 = 0x5C;
/// The holder's viewport sits past its vtable and header.
const HOLDER_VIEWPORT: u64 = 0x10;

#[derive(Clone, Copy, Default)]
struct Globals {
    slots: u64,
    viewports: u64,
    holder: u64,
    width: u64,
    height: u64,
}

static SLOTS: AtomicUsize = AtomicUsize::new(0);
static VIEWPORTS_AT: AtomicUsize = AtomicUsize::new(0);
static HOLDER: AtomicUsize = AtomicUsize::new(0);
static WIDTH: AtomicUsize = AtomicUsize::new(0);
static HEIGHT: AtomicUsize = AtomicUsize::new(0);
static SOURCE: AtomicU8 = AtomicU8::new(Source::Render as u8);

/// Where Draw takes the camera of what it places in the world.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The render thread's viewport, read when the frame is presented.
    Render,
    /// The game's viewport, the one GET_SCREEN_COORD_FROM_WORLD_COORD projects with.
    Game,
    /// The camera natives, read at the script tick.
    Tick,
}

impl Source {
    pub const ALL: [Source; 3] = [Source::Render, Source::Game, Source::Tick];

    pub fn name(self) -> &'static str {
        match self {
            Self::Render => "render",
            Self::Game => "game",
            Self::Tick => "tick",
        }
    }
}

pub fn source() -> Source {
    Source::ALL[usize::from(SOURCE.load(Ordering::Relaxed)).min(Source::ALL.len() - 1)]
}

pub fn set_source(source: Source) {
    SOURCE.store(source as u8, Ordering::Relaxed);
}

/// What a viewport turns a point of the world into: `[x, y, z, 1] * matrix`, divided by its w, lands in pixels of
/// a `size` screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Projection {
    pub matrix: [[f32; 4]; 4],
    pub size: [f32; 2],
}

fn decode(base: usize, rva: usize) -> Option<Instruction> {
    let bytes = read::<[u8; 15]>((base + rva) as u64)?;
    let mut decoder = Decoder::with_ip(64, &bytes, (base + rva) as u64, DecoderOptions::NONE);
    decoder.can_decode().then(|| decoder.decode())
}

fn target(base: usize, rva: usize, mnemonic: Mnemonic) -> Result<u64, String> {
    decode(base, rva)
        .filter(|i| i.mnemonic() == mnemonic && i.is_ip_rel_memory_operand())
        .map(|i| i.ip_rel_memory_address())
        .ok_or_else(|| format!("game+{rva:#x} is not the {mnemonic:?} of build {BUILD}"))
}

fn locate(base: usize, size: usize) -> Result<Globals, String> {
    if PICK_STRIDE + 15 > size || PROJECT_HOLDER + 15 > size {
        return Err("the game image is too small".into());
    }
    let stride = decode(base, PICK_STRIDE)
        .filter(|i| i.mnemonic() == Mnemonic::Imul && i.op_count() == 3 && i.immediate(2) == VIEWPORT_SIZE);
    if stride.is_none() {
        return Err(format!(
            "game+{PICK_STRIDE:#x} does not step viewports of {VIEWPORT_SIZE:#x} bytes"
        ));
    }
    Ok(Globals {
        slots: target(base, PICK_SLOTS, Mnemonic::Lea)?,
        viewports: target(base, PICK_VIEWPORTS, Mnemonic::Lea)?,
        holder: target(base, PROJECT_HOLDER, Mnemonic::Mov)?,
        height: target(base, PROJECT_HEIGHT, Mnemonic::Vmovd)?,
        width: target(base, PROJECT_WIDTH, Mnemonic::Vpinsrd)?,
    })
}

pub fn init(base: usize, size: usize, build: u32) -> Result<String, String> {
    if build != BUILD {
        return Err(format!("no viewport reading for game build {build}"));
    }
    let g = locate(base, size)?;
    SLOTS.store(g.slots as usize, Ordering::Release);
    VIEWPORTS_AT.store(g.viewports as usize, Ordering::Release);
    HOLDER.store(g.holder as usize, Ordering::Release);
    WIDTH.store(g.width as usize, Ordering::Release);
    HEIGHT.store(g.height as usize, Ordering::Release);
    Ok(format!(
        "viewports at game+{:#x}, the game's behind game+{:#x}: Draw projects with the frame's own",
        g.viewports - base as u64,
        g.holder - base as u64
    ))
}

fn globals() -> Option<Globals> {
    let g = Globals {
        slots: SLOTS.load(Ordering::Acquire) as u64,
        viewports: VIEWPORTS_AT.load(Ordering::Acquire) as u64,
        holder: HOLDER.load(Ordering::Acquire) as u64,
        width: WIDTH.load(Ordering::Acquire) as u64,
        height: HEIGHT.load(Ordering::Acquire) as u64,
    };
    (g.slots != 0).then_some(g)
}

fn slot(g: &Globals, offset: u64) -> Option<u64> {
    let index = u64::try_from(read::<i32>(g.slots + offset)?).ok()?;
    (index < VIEWPORTS).then(|| g.viewports + index * VIEWPORT_SIZE)
}

fn viewport(source: Source) -> Option<u64> {
    let g = globals()?;
    match source {
        Source::Render => slot(&g, RENDER_SLOT),
        Source::Game => {
            let holder = read::<u64>(g.holder).filter(|&h| h != 0)?;
            Some(holder + HOLDER_VIEWPORT)
        }
        Source::Tick => None,
    }
}

fn multiply(a: &[[f32; 4]; 4], b: &[[f32; 4]; 4]) -> [[f32; 4]; 4] {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..4).map(|k| a[r][k] * b[k][c]).sum()))
}

/// A viewport's three matrices, one after the other, as the game's world-to-screen composes them.
pub fn compose(rows: &[[f32; 4]; 12]) -> [[f32; 4]; 4] {
    let matrix = |at: usize| -> [[f32; 4]; 4] { std::array::from_fn(|r| rows[at + r]) };
    multiply(&multiply(&matrix(0), &matrix(4)), &matrix(8))
}

/// The projection of `source`, read now; `None` for the tick camera or where the game has none to read.
pub fn projection(source: Source) -> Option<Projection> {
    let g = globals()?;
    let rows = read::<[[f32; 4]; 12]>(viewport(source)?)?;
    let size = [read::<i32>(g.width)? as f32, read::<i32>(g.height)? as f32];
    let matrix = compose(&rows);
    (size[0] > 0.0 && size[1] > 0.0 && matrix.iter().flatten().all(|v| v.is_finite()))
        .then_some(Projection { matrix, size })
}

/// Which viewports the threads use now, for `drawcheck`.
pub fn describe() -> String {
    let Some(g) = globals() else {
        return "the game's viewports were not found: Draw uses the tick camera".into();
    };
    let index = |offset| read::<i32>(g.slots + offset).map_or("?".to_owned(), |i| i.to_string());
    let size = |at| read::<i32>(at).map_or("?".to_owned(), |v| v.to_string());
    format!(
        "viewport slots: update {}, render {}; the game projects into {}x{}",
        index(UPDATE_SLOT),
        index(RENDER_SLOT),
        size(g.width),
        size(g.height)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_three_matrices_compose_in_the_games_order() {
        let mut rows = [[0f32; 4]; 12];
        for (i, row) in rows.iter_mut().enumerate() {
            row[i % 4] = 1.0;
        }
        rows[3] = [5.0, 0.0, 0.0, 1.0];
        rows[4] = [2.0, 0.0, 0.0, 0.0];
        assert_eq!(
            compose(&rows),
            [
                [2.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [10.0, 0.0, 0.0, 1.0],
            ]
        );
    }

    #[test]
    fn the_viewport_reads_match_the_cached_game_image() {
        let Some(file) = crate::game::tick::tests::cached_image() else {
            eprintln!("skipped: no cached game image");
            return;
        };
        let image = crate::game::tick::tests::map_sections(&file);
        let base = image.as_ptr() as usize;
        let g = locate(base, image.len()).unwrap();
        let rva = |at: u64| at - base as u64;
        assert_eq!(
            [rva(g.slots), rva(g.viewports), rva(g.holder), rva(g.width), rva(g.height)],
            [0xA21_0CB8, 0xA94_BBB0, 0xA94_D9F0, 0x99F_ECF8, 0x99F_ECFC]
        );
    }
}
