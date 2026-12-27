import { bindings, defineConfig, defineContainer, exports } from "cf/config";

const variant = process.env.NACHO_BUILD_VARIANT;
if (!["container", "r2", "isolate"].includes(variant ?? "")) {
  throw new Error("Select a Worker variant with NACHO_BUILD_VARIANT");
}

const worker = "nacho-host-cf";
const container = variant === "container"
  ? defineContainer({
      name: "nacho-host-cf-sandboxcontainer",
      image: process.env.NACHO_IMAGE_TAG
        ? { reference: process.env.NACHO_IMAGE_TAG }
        : { dockerfile: "./sandboxd/Dockerfile" },
      instanceType: { vcpu: 2, memoryMib: 8192, diskMb: 20000 },
      maxInstances: 10,
    })
  : undefined;

export default defineConfig({
  worker: {
    name: worker,
    entrypoint: "entry.mjs",
    compatibilityDate: "2026-11-01",
    compatibilityFlags: ["nodejs_compat"],
    workersDev: true,
    observability: { enabled: true },
    env: {
      NACHO_SESSION: bindings.durableObject({ worker, exportName: "NachoSessionDo" }),
      SANDBOX_CONTAINER: bindings.durableObject({ worker, exportName: "SandboxContainer" }),
      LOADER: bindings.workerLoader(),
      NACHO_CONTAINER_SIZE: bindings.text("2 vCPU / 8 GiB / 20 GB"),
      ...(variant === "isolate" ? {} : { NACHO_STORAGE: bindings.r2({ name: "nacho-storage" }) }),
    },
    exports: {
      NachoSessionDo: exports.durableObject({ storage: "sqlite" }),
      SandboxContainer: exports.durableObject({ storage: "sqlite", container }),
    },
  },
  containers: container ? [container] : [],
});
