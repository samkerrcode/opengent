// Mounts the canvas isolation harness driver (#117) beside the app. Only imported from
// main.ts in builds made with VITE_ISOLATION_HARNESS=1.
import { mount } from "svelte";
import Harness from "./Harness.svelte";

export function mountHarness() {
  const host = document.createElement("div");
  document.body.appendChild(host);
  mount(Harness, { target: host });
}
