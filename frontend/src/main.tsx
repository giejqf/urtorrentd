// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 urtorrentd contributors

import "@fontsource-variable/geist";
import "@fontsource-variable/geist-mono";
import "~/app.css";

import { render } from "solid-js/web";

import { App } from "~/app";
import { Toaster } from "~/components/ui/sonner";
import { startTheme } from "~/lib/theme";

startTheme();

const root = document.getElementById("root");
if (root) {
  render(() => <App />, root);
  // Toasts get a root of their own beside `#root`, for the reason in
  // sonner.tsx. Not a <Portal> beside the routed page: with one there, the
  // redirects to sign-in and setup failed (`insertBefore` on a node no longer
  // in `#root`) and left the page blank. Every toast is text, so they need
  // none of the app's context.
  const toasts = document.body.appendChild(document.createElement("div"));
  render(() => <Toaster position="bottom-right" />, toasts);
}
