import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { ApiContext, createApi } from "./api";
import { App } from "./App";
import "./styles.css";

createApi().then((api) => {
  createRoot(document.getElementById("root")!).render(
    <StrictMode>
      <ApiContext.Provider value={api}>
        <App />
      </ApiContext.Provider>
    </StrictMode>,
  );
});
