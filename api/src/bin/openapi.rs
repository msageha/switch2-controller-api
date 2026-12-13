//! API の OpenAPI の schema を標準出力に書き出す。web UI (web/) は API の型をこの schema から作る。

fn main() {
    let schema = switch2_controller_api::app::openapi()
        .to_pretty_json()
        .expect("the schema serializes to JSON");
    println!("{schema}");
}
