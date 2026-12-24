import { describe, expect, it } from "vitest";

import { checkCapnpCompatibility } from "./checkCapnpCompatibility";

const filename = "PointCloud.capnp";
const published = `@0xa86f7c705d78fdb4;

using Pose = import "Pose.capnp".Pose;

struct PointCloud {
  # Point cloud origin
  pose @0 :Pose;
}
`;

describe("checkCapnpCompatibility", () => {
  it("allows comment updates and new fields", () => {
    const current = published.replace(
      "  # Point cloud origin\n  pose @0 :Pose;",
      "  # Pose of the point cloud\n  pose @0 :Pose;\n  frameId @1 :Text;",
    );

    expect(() => {
      checkCapnpCompatibility(filename, published, current);
    }).not.toThrow();
  });

  it.each([
    ['using Pose = import "Pose.capnp".Pose;', 'using Pose = import "Vector3.capnp".Vector3;'],
    ["pose @0 :Pose;", "pose @1 :Pose;"],
  ])("rejects a change to %s", (previous, replacement) => {
    expect(() => {
      checkCapnpCompatibility(filename, published, published.replace(previous, replacement));
    }).toThrow(`${filename} changed a published Cap'n Proto declaration: ${previous}`);
  });
});
