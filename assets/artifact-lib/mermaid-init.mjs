const diagram = document.querySelector("pre.mermaid");
const bundle = document.createElement("script");
bundle.src = new URL("./mermaid.min.js", import.meta.url).href;
bundle.crossOrigin = "anonymous";
bundle.addEventListener("load", async () => {
  const mermaid = globalThis.mermaid;
  mermaid.initialize({
    startOnLoad: false,
    securityLevel: "strict",
    htmlLabels: false,
    deterministicIds: true,
    deterministicIDSeed: "navak-diagram",
    suppressErrorRendering: true,
    theme: matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "default",
  });
  const source = diagram.textContent;
  try {
    await mermaid.run({ nodes: [diagram] });
  } catch (error) {
    // Preserve the source of an invalid diagram in a selectable text node.
    diagram.textContent = source;
    diagram.title = String(error.message ?? error);
  }
});
document.head.append(bundle);
