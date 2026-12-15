#[link(name = "CoreMedia", kind = "framework")]
#[link(name = "Foundation", kind = "framework")]
#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    static kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms: *const std::ffi::c_void;
}

fn main() {
    assert!(!unsafe { kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms }.is_null());
}
