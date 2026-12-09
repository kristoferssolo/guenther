"use strict";

const webApp = window.Telegram.WebApp;
const output = document.getElementById("wrapped");

webApp.ready();

async function load() {
  const response = await fetch("/api/wrapped", {
    headers: { Authorization: `tma ${webApp.initData}` },
  });
  const body = await response.json();
  if (!response.ok) {
    output.textContent = body.error;
    return;
  }
  const { name, messages, seat } = body.me;
  output.textContent = `${name}: ${messages} messages, ${seat.kind} seat`;
}

load().catch(() => {
  output.textContent = "unavailable";
});
