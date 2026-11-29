import { create } from "zustand";
import { reportDiagnostic } from "@/lib/diagnostics";

export type ToastKind = "info" | "ach" | "warn";
export interface ToastItem {
  id: number;
  kicker: string;
  title: string;
  meta?: string;
  kind: ToastKind;
  iconUrl?: string | null;
  createdAt: number;
}
type PendingToast = { item: ToastItem; ttl: number };
interface ToastState {
  items: ToastItem[];
  pendingAchievements: PendingToast[];
  push: (t: Omit<ToastItem, "id" | "createdAt">, ttl?: number) => void;
  dismiss: (id: number) => void;
  clear: () => void;
}
let seq = 1;
const timers = new Map<number, ReturnType<typeof setTimeout>>();
const schedule = (id: number, ttl: number) => {
  timers.set(id, globalThis.setTimeout(() => useToasts.getState().dismiss(id), ttl));
};

export const useToasts = create<ToastState>((set, get) => ({
  items: [],
  pendingAchievements: [],
  push(t, ttl = 3400) {
    const item: ToastItem = { ...t, id: seq++, createdAt: Date.now() };
    const duration = Math.max(500, ttl);
    if (t.kind === "ach") {
      if (get().items.some((x) => x.kind === "ach")) {
        set({ pendingAchievements: [...get().pendingAchievements, { item, ttl: duration }] });
        return;
      }
      set({ items: [...get().items, item] });
    } else {
      // Ordinary messages must never evict an active/queued achievement.
      const normal = get().items.filter((x) => x.kind !== "ach");
      for (const removed of normal.slice(0, Math.max(0, normal.length - 2))) {
        clearTimeout(timers.get(removed.id));
        timers.delete(removed.id);
      }
      set({ items: [...normal.slice(-2), ...get().items.filter((x) => x.kind === "ach"), item] });
    }
    schedule(item.id, duration);
  },
  dismiss(id) {
    clearTimeout(timers.get(id));
    timers.delete(id);
    const wasAchievement = get().items.some((x) => x.id === id && x.kind === "ach");
    const items = get().items.filter((x) => x.id !== id);
    if (wasAchievement && get().pendingAchievements.length) {
      const [next, ...pendingAchievements] = get().pendingAchievements;
      set({ items: [...items, next.item], pendingAchievements });
      // Start the clock on presentation, not on arrival in the queue.
      schedule(next.item.id, next.ttl);
    } else {
      set({ items, pendingAchievements: get().pendingAchievements.filter((x) => x.item.id !== id) });
    }
  },
  clear() {
    for (const timer of timers.values()) clearTimeout(timer);
    timers.clear();
    set({ items: [], pendingAchievements: [] });
  },
}));
export const toast = {
  info(title: string, meta?: string, kicker = "星匣") {
    useToasts.getState().push({ kicker, title, meta, kind: "info" });
  },
  achievement(title: string, meta?: string, iconUrl?: string | null, ttl = 4600) {
    useToasts.getState().push({ kicker: "成就解锁", title, meta, kind: "ach", iconUrl }, ttl);
  },
  warn(title: string, meta?: string, kicker = "出错了") {
    reportDiagnostic("warning", `${kicker}: ${title}${meta ? ` · ${meta}` : ""}`);
    useToasts.getState().push({ kicker, title, meta, kind: "warn" }, 5200);
  },
};
