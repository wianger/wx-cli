#[cfg(not(windows))]
compile_error!("wx 只支持 Windows");

mod config;
mod sqlcipher;
mod scanner;
mod data;
mod cli;
mod attachment;
#[cfg(test)]
mod test_dir;

fn main() {
    cli::run();
}
