mod config;
mod crypto;
mod scanner;
mod data;
mod cli;
mod attachment;
#[cfg(test)]
mod test_dir;

fn main() {
    cli::run();
}
