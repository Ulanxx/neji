import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import "./styles.css";
import { PopoverApp } from "./PopoverApp";

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <PopoverApp />
  </StrictMode>,
);
