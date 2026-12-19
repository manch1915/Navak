use wit_component::{ComponentEncoder, StringEncoding, embed_component_metadata};

// Embed the real WIT into a source module. The encoder generates its canonical adapters.
pub(crate) fn guest_module(source: &str) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut resolver = wit_parser::Resolve::default();
    let (package, _) = resolver.push_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/wit"))?;
    let world = resolver.select_world(&[package], Some("plugin"))?;
    let mut module = wat::parse_str(source)?;
    embed_component_metadata(&mut module, &resolver, world, StringEncoding::UTF8, false)?;
    Ok(ComponentEncoder::default()
        .module(&module)?
        .validate(true)
        .encode()?)
}
