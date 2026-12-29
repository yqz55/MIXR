#[path = "../../build-support/resources.rs"]
mod resources;
fn main() {
    resources::embed("MIXR.exe", "MIXR");
}
