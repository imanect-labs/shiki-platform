// 同梱画面。`window.__TAURI__` を全部の窓に配らないよう withGlobalTauri は切り、呼び出しの口だけを直接使う。
"use strict";

const invoke = (command, args) => window.__TAURI_INTERNALS__.invoke(command, args);
const find = (id) => document.getElementById(id);
const views = ["connecting", "failure", "form"];
const input = find("address");

/// 直前に試したアドレス（「もう一度」で使う）。
let address = "";

function show(view) {
  for (const id of views) find(id).hidden = id !== view;
  for (const p of document.querySelectorAll(".address")) p.textContent = address;
}

function showForm(error = "") {
  show("form");
  find("form-error").textContent = error;
  input.setAttribute("aria-invalid", String(error !== ""));
  input.focus();
  input.select();
}

function showFailure({ message, hint }) {
  find("failure-message").textContent = message;
  find("failure-hint").textContent = hint;
  show("failure");
  find("failure").querySelector("h1").focus();
}

async function connect() {
  show("connecting");
  try {
    // うまくいけば、この画面はアプリ側が閉じる。
    await invoke("connect", { address });
  } catch (failure) {
    if (typeof failure === "string") showFailure({ message: failure, hint: "" });
    // 次にすることの案内が無いもの（アドレスの書き間違いなど）は、入力欄に戻して直してもらう。
    else if (failure.hint === "") showForm(failure.message);
    else showFailure(failure);
  }
}

find("form").addEventListener("submit", (event) => {
  event.preventDefault();
  address = input.value.trim();
  connect();
});
input.addEventListener("input", () => {
  find("form-error").textContent = "";
  input.removeAttribute("aria-invalid");
});
find("retry").addEventListener("click", connect);
find("edit").addEventListener("click", () => {
  input.value = address;
  showForm();
});
find("cancel").addEventListener("click", () => invoke("cancel_setup"));

invoke("setup_state").then((state) => {
  address = state.address ?? "";
  input.value = address;
  find("cancel").hidden = !state.can_cancel;
  if (state.lost) {
    showFailure({ message: state.lost, hint: "接続が戻ったら「もう一度」を押してください。" });
  } else if (state.connect_now) {
    connect();
  } else {
    showForm();
  }
});
