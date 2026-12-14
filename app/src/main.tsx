import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { createApi } from "./api";
import { Root } from "./Root";
import "./styles.css";

createApi().then((api) => {
  createRoot(document.getElementById("root")!).render(
    <StrictMode>
      <Root api={api} />
    </StrictMode>,
  );
});
