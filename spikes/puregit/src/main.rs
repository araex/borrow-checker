mod backend;

fn main() {
    spike_common::runner::main_with(&backend::Backend::new(), "spike-puregit");
}
