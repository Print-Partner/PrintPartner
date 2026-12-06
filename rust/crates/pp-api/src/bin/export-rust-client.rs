//! Writes the `web/packages/rust-client` generator input to the given path.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().collect();
    let [_, path] = args.as_slice() else {
        return Err("Usage: export-rust-client PATH".into());
    };
    let mut document = pp_api::client_contract::document()?;
    pp_api::send_queue::client_document(&mut document)?;
    pp_api::kit_catalog::client_document(&mut document)?;
    pp_api::path_hints::client_document(&mut document)?;
    pp_api::builds::stack_preset::client_document(&mut document)?;
    pp_api::builds::recipe::client_document(&mut document)?;
    pp_api::first_run::client_document(&mut document)?;
    let document = pp_api::catalog::contract::client_document(document)?;
    std::fs::write(
        path,
        pp_api::printer_host::probe::client_document(document)?,
    )?;
    Ok(())
}
