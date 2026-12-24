import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";

function git(...args: string[]): string {
  return execFileSync("git", args, { encoding: "utf-8" });
}

/** Checks that a generated schema preserves all published declarations and imports. */
export function checkCapnpCompatibility(file: string, previous: string, current: string): void {
  const currentLines = new Set(current.split("\n"));
  for (const line of previous.split("\n")) {
    // An imported alias can change a field's type without changing its declaration.
    if (/^(?:@0x|using |\s*(?:struct |enum |\w+ @\d+))/.test(line) && !currentLines.has(line)) {
      throw new Error(`${file} changed a published Cap'n Proto declaration: ${line.trim()}`);
    }
  }
}

if (require.main === module) {
  const base = process.argv[2];
  if (base == undefined) {
    throw new Error("Pass the Git revision containing the published Cap'n Proto definitions");
  }
  const files = git("ls-tree", "--full-tree", "-r", "--name-only", base, "schemas/capnp/foxglove")
    .trim()
    .split("\n")
    .filter(Boolean);
  for (const file of files) {
    checkCapnpCompatibility(file, git("show", `${base}:${file}`), readFileSync(file, "utf-8"));
  }
}
