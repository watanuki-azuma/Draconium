document.getElementById("close-child").addEventListener("click", () => {
  const host = window.Draconium?.window;
  if (!host?.close || !host.close().ok) window.close();
});
