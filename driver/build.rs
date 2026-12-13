fn main() -> Result<(), wdk_build::ConfigError> {
    wdk_build::configure_wdk_binary_build()?;
    // USBD_CreateConfigurationRequestEx / USBD_ParseConfigurationDescriptorEx
    // live in usbd.lib (bcbtums.sys imports them from USBD.SYS as well).
    println!("cargo:rustc-link-lib=usbd");
    // IoCreateDeviceSecure (static helper library)
    println!("cargo:rustc-link-lib=static=wdmsec");
    Ok(())
}
