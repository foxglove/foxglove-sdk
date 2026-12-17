import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";

const base = process.argv[2];
if (base == undefined) {
  throw new Error("Pass the Git revision containing the published Cap'n Proto definitions");
}

function git(...args: string[]): string {
  return execFileSync("git", args, { encoding: "utf-8" });
}

const files = git("ls-tree", "--full-tree", "-r", "--name-only", base, "schemas/capnp/foxglove")
  .trim()
  .split("\n")
  .filter(Boolean);

for (const file of files) {
  const previous = git("show", `${base}:${file}`);
  const current = new Set(readFileSync(file, "utf-8").split("\n"));
  for (const line of previous.split("\n")) {
    // Compare declarations and wire assignments. Comments can evolve independently.
    if (/^(?:@0x|\s*(?:struct |enum |\w+ @\d+))/.test(line) && !current.has(line)) {
      throw new Error(`${file} changed a published Cap'n Proto declaration: ${line.trim()}`);
    }
  }
}
