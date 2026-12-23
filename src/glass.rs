//! The composition tree and the native half of the glass.
//!
//! Back to front: a navy backdrop, the active page, one pair of backdrop-blur
//! visuals per island, then the transparent UI webview that draws text, tint
//! and highlights. The blur samples the live page, which CSS could not do
//! because the page is a different webview.

use std::cell::RefCell;
use std::collections::HashMap;

use serde::Deserialize;
use windows::core::{implement, Interface, Result, GUID, HSTRING, PCWSTR};
use windows::Foundation::{IPropertyValue, PropertyValue};
use windows::Graphics::Effects::{
    IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectSource_Impl, IGraphicsEffect_Impl,
};
use windows::Win32::Foundation::{E_BOUNDS, E_INVALIDARG, HWND};
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::System::WinRT::Graphics::Direct2D::{
    IGraphicsEffectD2D1Interop, IGraphicsEffectD2D1Interop_Impl, GRAPHICS_EFFECT_PROPERTY_MAPPING,
    GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT,
};
use windows::UI::Color;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    CompositionEffectSourceParameter, CompositionRoundedRectangleGeometry, Compositor,
    ContainerVisual, SpriteVisual,
};
use windows_numerics::{Vector2, Vector3};

const CLSID_GAUSSIAN_BLUR: GUID = GUID::from_u128(0x1feb6d69_2fe6_4ac9_8c58_1d7f93e7a6a5);
const CLSID_SATURATION: GUID = GUID::from_u128(0x5cb2d9cf_327d_459f_a0ce_40c0b2086bf7);

enum Prop {
    F(f32),
    U(u32),
}

/// A built-in Direct2D effect described to the system compositor.
#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct Effect {
    id: GUID,
    props: Vec<Prop>,
    source: IGraphicsEffectSource,
}

impl IGraphicsEffectSource_Impl for Effect_Impl {}

impl IGraphicsEffect_Impl for Effect_Impl {
    fn Name(&self) -> Result<HSTRING> {
        Ok(HSTRING::new())
    }
    fn SetName(&self, _: &HSTRING) -> Result<()> {
        Ok(())
    }
}

impl IGraphicsEffectD2D1Interop_Impl for Effect_Impl {
    fn GetEffectId(&self) -> Result<GUID> {
        Ok(self.id)
    }
    fn GetNamedPropertyMapping(
        &self,
        _: &PCWSTR,
        index: *mut u32,
        mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
    ) -> Result<()> {
        if index.is_null() || mapping.is_null() {
            return Err(E_INVALIDARG.into());
        }
        // SAFETY: both checked non-null; the caller owns them for this call.
        unsafe {
            *index = 0;
            *mapping = GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT;
        }
        Ok(())
    }
    fn GetPropertyCount(&self) -> Result<u32> {
        Ok(self.props.len() as u32)
    }
    fn GetProperty(&self, index: u32) -> Result<IPropertyValue> {
        match self.props.get(index as usize) {
            Some(Prop::F(v)) => PropertyValue::CreateSingle(*v)?.cast(),
            Some(Prop::U(v)) => PropertyValue::CreateUInt32(*v)?.cast(),
            None => Err(E_BOUNDS.into()),
        }
    }
    fn GetSource(&self, index: u32) -> Result<IGraphicsEffectSource> {
        if index == 0 {
            Ok(self.source.clone())
        } else {
            Err(E_BOUNDS.into())
        }
    }
    fn GetSourceCount(&self) -> Result<u32> {
        Ok(1)
    }
}

/// One island as the UI measured it, in device-independent pixels.
#[derive(Deserialize, Clone)]
pub struct Shape {
    pub id: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub r: f32,
    pub o: f32,
}

struct Layer {
    visual: SpriteVisual,
    geometry: CompositionRoundedRectangleGeometry,
}

impl Layer {
    fn place(&self, s: &Shape, inset: f32, scale: f32) -> Result<()> {
        let size = Vector2 {
            X: ((s.w - 2.0 * inset) * scale).max(0.0),
            Y: ((s.h - 2.0 * inset) * scale).max(0.0),
        };
        let r = ((s.r - inset) * scale)
            .max(0.0)
            .min(size.X / 2.0)
            .min(size.Y / 2.0);
        self.visual.SetOffset(Vector3 {
            X: (s.x + inset) * scale,
            Y: (s.y + inset) * scale,
            Z: 0.0,
        })?;
        self.visual.SetSize(size)?;
        self.geometry.SetSize(size)?;
        self.geometry.SetCornerRadius(Vector2 { X: r, Y: r })?;
        // Opacity goes on the sprite itself: an ancestor's opacity would
        // isolate the group and leave the backdrop with nothing to sample.
        self.visual.SetOpacity(s.o.clamp(0.0, 1.0))
    }
}

pub struct Glass {
    compositor: Compositor,
    _target: DesktopWindowTarget,
    background: SpriteVisual,
    pages: ContainerVisual,
    glass: ContainerVisual,
    pub ui: ContainerVisual,
    islands: RefCell<HashMap<String, [Layer; 2]>>,
}

impl Glass {
    pub fn new(hwnd: HWND) -> Result<Self> {
        let compositor = Compositor::new()?;
        let interop: ICompositorDesktopInterop = compositor.cast()?;
        // SAFETY: hwnd is a live window owned by this thread, which has a
        // DispatcherQueue (created in main before the window).
        let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, false)? };
        let root = compositor.CreateContainerVisual()?;
        let background = compositor.CreateSpriteVisual()?;
        background.SetBrush(&compositor.CreateColorBrushWithColor(Color {
            A: 255,
            R: 2,
            G: 2,
            B: 4,
        })?)?;
        let pages = compositor.CreateContainerVisual()?;
        let glass = compositor.CreateContainerVisual()?;
        let ui = compositor.CreateContainerVisual()?;
        let children = root.Children()?;
        children.InsertAtTop(&background)?;
        children.InsertAtTop(&pages)?;
        children.InsertAtTop(&glass)?;
        children.InsertAtTop(&ui)?;
        target.SetRoot(&root)?;
        Ok(Self {
            compositor,
            _target: target,
            background,
            pages,
            glass,
            ui,
            islands: RefCell::default(),
        })
    }

    pub fn resize(&self, w: i32, h: i32) -> Result<()> {
        self.background.SetSize(Vector2 {
            X: w as f32,
            Y: h as f32,
        })
    }

    /// A visual for one tab's page, hidden until shown.
    pub fn new_page(&self) -> Result<ContainerVisual> {
        let v = self.compositor.CreateContainerVisual()?;
        v.SetIsVisible(false)?;
        self.pages.Children()?.InsertAtTop(&v)?;
        Ok(v)
    }

    pub fn remove_page(&self, page: &ContainerVisual) -> Result<()> {
        self.pages.Children()?.Remove(page)
    }

    fn layer(&self, blur: f32, saturation: f32) -> Result<Layer> {
        let backdrop = CompositionEffectSourceParameter::Create(&HSTRING::from("page"))?;
        // Properties in D2D order: deviation, optimization (balanced), border (hard).
        let blurred: IGraphicsEffect = Effect {
            id: CLSID_GAUSSIAN_BLUR,
            props: vec![Prop::F(blur), Prop::U(1), Prop::U(1)],
            source: backdrop.cast()?,
        }
        .into();
        let vivid: IGraphicsEffect = Effect {
            id: CLSID_SATURATION,
            props: vec![Prop::F(saturation)],
            source: blurred.cast()?,
        }
        .into();
        let brush = self.compositor.CreateEffectFactory(&vivid)?.CreateBrush()?;
        brush.SetSourceParameter(
            &HSTRING::from("page"),
            &self.compositor.CreateBackdropBrush()?,
        )?;
        let visual = self.compositor.CreateSpriteVisual()?;
        visual.SetBrush(&brush)?;
        let geometry = self.compositor.CreateRoundedRectangleGeometry()?;
        visual.SetClip(&self.compositor.CreateGeometricClipWithGeometry(&geometry)?)?;
        self.glass.Children()?.InsertAtTop(&visual)?;
        Ok(Layer { visual, geometry })
    }

    /// Match the native blur to the islands the UI just drew.
    pub fn set_islands(&self, shapes: &[Shape], scale: f32) -> Result<()> {
        let mut islands = self.islands.borrow_mut();
        for (id, layers) in islands.iter() {
            if !shapes.iter().any(|s| s.id == *id) {
                for l in layers {
                    l.visual.SetOpacity(0.0)?;
                }
            }
        }
        for s in shapes
            .iter()
            .filter(|s| [s.x, s.y, s.w, s.h, s.r, s.o].iter().all(|v| v.is_finite()))
        {
            if !islands.contains_key(&s.id) {
                // A lightly blurred, vivid rim under a heavily blurred body
                // reads as the thicker, brighter edge of a lens.
                let layers = [self.layer(2.5, 1.9)?, self.layer(16.0, 1.6)?];
                islands.insert(s.id.clone(), layers);
            }
            let [rim, body] = &islands[&s.id];
            rim.place(s, 0.0, scale)?;
            body.place(s, 2.5, scale)?;
        }
        Ok(())
    }
}
