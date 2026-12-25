//! Native Windows.UI.Composition crystalline glass backdrop (inspired by
//! `fursonek/smooth` `crates/compose`, MIT/Apache-2.0):
//! `HostBackdropBrush -> D2D1Saturation(1.55 dark / 1.35 light)`.
//!
//! Raw `HostBackdropBrush` washes out wallpaper colours; boosting saturation
//! restores vibrant, crystal-clear glass depth without heavy frosted muddiness.

use std::sync::Mutex;

use windows::Foundation::{IPropertyValue, PropertyValue};
use windows::Graphics::Effects::{IGraphicsEffect, IGraphicsEffect_Impl, IGraphicsEffectSource, IGraphicsEffectSource_Impl};
use windows::UI::Composition::{CompositionBrush, CompositionEffectSourceParameter, Compositor};
use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::Graphics::Direct2D::CLSID_D2D1Saturation;
use windows::Win32::System::WinRT::Graphics::Direct2D::{
    GRAPHICS_EFFECT_PROPERTY_MAPPING, GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT, IGraphicsEffectD2D1Interop, IGraphicsEffectD2D1Interop_Impl,
};
use windows::core::{GUID, HSTRING, Interface, PCWSTR, Result, implement};

/// Wrapper for WinRT effect source pointers used synchronously during
/// `Compositor::CreateEffectFactory` on the UI thread.
struct SendSource(IGraphicsEffectSource);
unsafe impl Send for SendSource {}
unsafe impl Sync for SendSource {}

#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct SaturationEffect {
    name: Mutex<HSTRING>,
    saturation: f32,
    source: SendSource,
}

impl IGraphicsEffectSource_Impl for SaturationEffect_Impl {}

impl IGraphicsEffect_Impl for SaturationEffect_Impl {
    fn Name(&self) -> Result<HSTRING> {
        Ok(self.name.lock().map(|g| g.clone()).unwrap_or_default())
    }

    fn SetName(&self, name: &HSTRING) -> Result<()> {
        if let Ok(mut g) = self.name.lock() {
            *g = name.clone();
        }
        Ok(())
    }
}

impl IGraphicsEffectD2D1Interop_Impl for SaturationEffect_Impl {
    fn GetEffectId(&self) -> Result<GUID> {
        Ok(CLSID_D2D1Saturation)
    }

    fn GetNamedPropertyMapping(
        &self,
        name: &PCWSTR,
        index: *mut u32,
        mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
    ) -> Result<()> {
        let s = unsafe { name.to_string().unwrap_or_default() };
        if s == "Saturation" {
            unsafe {
                *index = 0; // D2D1_SATURATION_PROP_SATURATION
                *mapping = GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT;
            }
            Ok(())
        } else {
            Err(windows::core::Error::from(E_INVALIDARG))
        }
    }

    fn GetPropertyCount(&self) -> Result<u32> {
        Ok(1)
    }

    fn GetProperty(&self, index: u32) -> Result<IPropertyValue> {
        if index == 0 {
            PropertyValue::CreateSingle(self.saturation)?.cast()
        } else {
            Err(windows::core::Error::from(E_INVALIDARG))
        }
    }

    fn GetSource(&self, index: u32) -> Result<IGraphicsEffectSource> {
        if index == 0 { Ok(self.source.0.clone()) } else { Err(windows::core::Error::from(E_INVALIDARG)) }
    }

    fn GetSourceCount(&self) -> Result<u32> {
        Ok(1)
    }
}

/// Builds a vibrant `smooth`-style `CompositionEffectBrush` over `HostBackdropBrush`.
/// Falls back to plain `CreateHostBackdropBrush()` if the effect pipeline is unavailable.
pub fn create_backdrop(c: &Compositor, light: bool) -> Result<CompositionBrush> {
    if let Ok(brush) = try_effect_backdrop(c, light) {
        return Ok(brush);
    }
    c.CreateHostBackdropBrush()?.cast()
}

fn try_effect_backdrop(c: &Compositor, light: bool) -> Result<CompositionBrush> {
    let source_name = HSTRING::from("backdrop");
    let source_param: IGraphicsEffectSource = CompositionEffectSourceParameter::Create(&source_name)?.cast()?;

    let sat: IGraphicsEffect = SaturationEffect {
        name: Mutex::new(HSTRING::from("Saturation")),
        saturation: if light { 1.35 } else { 1.55 },
        source: SendSource(source_param),
    }
    .into();

    let factory = c.CreateEffectFactory(&sat)?;
    let brush = factory.CreateBrush()?;
    let host: CompositionBrush = c.CreateHostBackdropBrush()?.cast()?;
    brush.SetSourceParameter(&source_name, &host)?;
    brush.cast()
}
