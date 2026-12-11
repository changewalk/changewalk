// Builds the guide crate (../../guide) to WebAssembly and puts it beside the
// compiled extension, which loads it at run time. The crate is the one
// implementation of the reading order; nothing of it is written again here.
const { execFileSync } = require("child_process");
const fs = require("fs");
const path = require("path");

const root = path.resolve(__dirname, "../..");
const target = "wasm32-unknown-unknown";

try {
  execFileSync(
    "cargo",
    ["build", "--package", "changewalk-guide", "--lib", "--release", "--target", target],
    { cwd: root, stdio: "inherit" },
  );
} catch {
  console.error(`\nCould not build the guide. It needs Rust with the ${target} target:\n  rustup target add ${target}`);
  process.exit(1);
}

const wasm = path.join(root, "target", target, "release", "changewalk_guide.wasm");
// `out` is the bundle; `out-test` is where the unit tests are compiled to.
for (const dir of ["out", "out-test"]) {
  fs.mkdirSync(path.join(__dirname, dir), { recursive: true });
  fs.copyFileSync(wasm, path.join(__dirname, dir, "guide.wasm"));
}
