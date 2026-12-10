import { mount } from "svelte";
import App from "./App.svelte";
import { product } from "$lib/generated/product";
import "./styles/tokens.css";
import "./styles/base.css";
import "./styles/hljs.css";

document.title = product.displayName;

export default mount(App, { target: document.getElementById("app")! });

// Dev-only canvas isolation harness (scripts/dev/isolation-harness). The condition is replaced
// at build time, so a normal build contains none of it.
if (import.meta.env.VITE_ISOLATION_HARNESS === "1") {
  void import("./features/isolation-harness/mount").then((m) => m.mountHarness());
}
