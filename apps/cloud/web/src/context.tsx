import {
  createContext,
  createMemo,
  createSignal,
  refresh,
  useContext,
  type Accessor,
} from "solid-js";
import { api, type MeResponse } from "./api";

export interface ToastItem {
  id: number;
  kind: "info" | "success" | "warning" | "error";
  title: string;
  detail?: string;
}

export interface AppContextValue {
  me: Accessor<MeResponse>;
  authVersion: Accessor<number>;
  refreshMe: () => void;
  logout: () => Promise<void>;
  toasts: Accessor<ToastItem[]>;
  pushToast: (toast: Omit<ToastItem, "id">) => void;
  dismissToast: (id: number) => void;
}

export const AppContext = createContext<AppContextValue>();

export function createAppContextValue(): AppContextValue {
  const me = createMemo(() => api.me());
  const [authVersion, setAuthVersion] = createSignal(0);
  const [toasts, setToasts] = createSignal<ToastItem[]>([]);
  let nextToastId = 1;

  const dismissToast = (id: number) => {
    setToasts((prev) => prev.filter((t) => t.id !== id));
  };

  const pushToast = (toast: Omit<ToastItem, "id">) => {
    const id = nextToastId++;
    setToasts((prev) => [...prev.slice(-3), { ...toast, id }]);
    window.setTimeout(() => dismissToast(id), 5200);
  };

  const refreshMe = () => {
    refresh(me);
  };

  const logout = async () => {
    await api.logout();
    setAuthVersion((v) => v + 1);
    refresh(me);
    pushToast({ kind: "info", title: "Signed out" });
  };

  return { me, authVersion, refreshMe, logout, toasts, pushToast, dismissToast };
}

export function useApp(): AppContextValue {
  return useContext(AppContext);
}
