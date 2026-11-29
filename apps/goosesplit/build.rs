//! Gives the executable its icon, its version information and its manifest.
//!
//! The manifest asks for administrator rights: the app controls a kernel driver and changes a
//! network adapter setting, and neither works without them. It also opts in to per-monitor DPI
//! awareness and long paths.

const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="dev.zcarecrow.goosesplit" version="1.0.0.0"/>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="requireAdministrator" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
</assembly>
"#;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../assets/app-icon/goosesplit.ico");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    let mut resource = winresource::WindowsResource::new();
    resource.set_icon("../../assets/app-icon/goosesplit.ico");
    resource.set_manifest(MANIFEST);
    resource.set("ProductName", "GooseSplit");
    resource.set("FileDescription", "GooseSplit");
    resource.set("LegalCopyright", "GPL-3.0-or-later. An unofficial tool, not affiliated with GOOSE B.V.");
    if let Err(error) = resource.compile() {
        // Without the manifest the app would start without administrator rights and could do
        // nothing useful: fail the build instead.
        panic!("could not compile the Windows resources: {error}");
    }
}
