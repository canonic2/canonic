fn main() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
        && std::env::var("DEBUG").as_deref() == Ok("false")
    {
        // Honor the profile's symbol setting when linking native OpenSSL objects.
        println!("cargo:rustc-link-arg=/DEBUG:NONE");
    }
}
