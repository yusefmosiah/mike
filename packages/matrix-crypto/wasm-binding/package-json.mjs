// Writes the built package's package.json (stdout) from upstream's at the
// pin (argv[2]): the same entry points and files, under this package's name
// and licence. Run by build.sh.
import { readFileSync } from "node:fs";

const upstream = JSON.parse(readFileSync(process.argv[2], "utf8"));
const pkg = {
    name: "hybrid-crypto-wasm",
    version: "0.0.0",
    private: true,
    description: "WebAssembly binding of a hybrid-only matrix-sdk-crypto build (unaudited; tests only)",
    license: "AGPL-3.0-only",
    type: "module",
    exports: upstream.exports,
    files: [...upstream.files, "LICENSE", "NOTICE", "BUILD-INFO"],
    engines: upstream.engines,
};
process.stdout.write(JSON.stringify(pkg, null, 4) + "\n");
