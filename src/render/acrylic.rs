//! Native Windows.UI.Composition Acrylic backdrop brush (zero Win2D dependency):
//! `HostBackdropBrush -> D2D1Saturation -> D2D1GaussianBlur`.
//!
//! Compared to raw `CreateHostBackdropBrush()` + a flat colour overlay, adding
//! saturation boost and balanced Gaussian blur gives both light and dark glass
//! a clean, vibrant frosted look without muddiness on bright wallpapers.

use std::sync::Mutex;

use windows::Foundation::{IPropertyValue, PropertyValue};
use windows::Graphics::Effects::{IGraphicsEffect, IGraphicsEffect_Impl, IGraphicsEffectSource, IGraphicsEffectSource_Impl};
use windows::UI::Composition::{CompositionBrush, CompositionEffectSourceParameter, Compositor};
use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::Graphics::Direct2D::{CLSID_D2D1GaussianBlur, CLSID_D2D1Saturation};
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

#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct GaussianBlurEffect {
    name: Mutex<HSTRING>,
    blur_amount: f32,
    source: SendSource,
}

impl IGraphicsEffectSource_Impl for GaussianBlurEffect_Impl {}

impl IGraphicsEffect_Impl for GaussianBlurEffect_Impl {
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

impl IGraphicsEffectD2D1Interop_Impl for GaussianBlurEffect_Impl {
    fn GetEffectId(&self) -> Result<GUID> {
        Ok(CLSID_D2D1GaussianBlur)
    }

    fn GetNamedPropertyMapping(
        &self,
        name: &PCWSTR,
        index: *mut u32,
        mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
    ) -> Result<()> {
        let s = unsafe { name.to_string().unwrap_or_default() };
        if s == "BlurAmount" {
            unsafe {
                *index = 0; // D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION
                *mapping = GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT;
            }
            Ok(())
        } else {
            Err(windows::core::Error::from(E_INVALIDARG))
        }
    }

    fn GetPropertyCount(&self) -> Result<u32> {
        Ok(3)
    }

    fn GetProperty(&self, index: u32) -> Result<IPropertyValue> {
        let insp = match index {
            0 => PropertyValue::CreateSingle(self.blur_amount)?, // StandardDeviation (px)
            1 => PropertyValue::CreateUInt32(1)?,                // Optimization: Balanced
            2 => PropertyValue::CreateUInt32(1)?,                // BorderMode: Hard
            _ => return Err(windows::core::Error::from(E_INVALIDARG)),
        };
        insp.cast()
    }

    fn GetSource(&self, index: u32) -> Result<IGraphicsEffectSource> {
        if index == 0 { Ok(self.source.0.clone()) } else { Err(windows::core::Error::from(E_INVALIDARG)) }
    }

    fn GetSourceCount(&self) -> Result<u32> {
        Ok(1)
    }
}

/// Builds a vibrant Acrylic-style `CompositionEffectBrush` over `HostBackdropBrush`.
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

    let sat: IGraphicsEffectSource = SaturationEffect {
        name: Mutex::new(HSTRING::from("Saturation")),
        saturation: if light { 1.38 } else { 1.22 },
        source: SendSource(source_param),
    }
    .into();

    let blur: IGraphicsEffect = GaussianBlurEffect {
        name: Mutex::new(HSTRING::from("Blur")),
        blur_amount: if light { 24.0 } else { 20.0 },
        source: SendSource(sat),
    }
    .into();

    let factory = c.CreateEffectFactory(&blur)?;
    let brush = factory.CreateBrush()?;
    let host: CompositionBrush = c.CreateHostBackdropBrush()?.cast()?;
    brush.SetSourceParameter(&source_name, &host)?;
    brush.cast()
}
