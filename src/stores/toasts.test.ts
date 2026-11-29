import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { toast, useToasts } from "@/stores/toasts";

const achievements = () => useToasts.getState().items.filter((x) => x.kind === "ach").map((x) => x.title);
beforeEach(() => { vi.useFakeTimers(); useToasts.getState().clear(); });
afterEach(() => { useToasts.getState().clear(); vi.useRealTimers(); });

describe("achievement FIFO", () => {
  it("preserves a burst larger than the old four-message limit", () => {
    for (let i = 0; i < 12; i++) toast.achievement(`achievement ${i}`);
    expect(achievements()).toEqual(["achievement 0"]);
    expect(useToasts.getState().pendingAchievements).toHaveLength(11);
    for (let i = 1; i < 12; i++) {
      vi.advanceTimersByTime(4600);
      expect(achievements()).toEqual([`achievement ${i}`]);
    }
    vi.advanceTimersByTime(4600);
    expect(achievements()).toEqual([]);
  });
  it("gives queued items their full display duration", () => {
    toast.achievement("first");
    vi.advanceTimersByTime(4500);
    toast.achievement("second");
    vi.advanceTimersByTime(100);
    expect(achievements()).toEqual(["second"]);
    vi.advanceTimersByTime(4599);
    expect(achievements()).toEqual(["second"]);
    vi.advanceTimersByTime(1);
    expect(achievements()).toEqual([]);
  });
  it("does not let ordinary notifications displace achievements", () => {
    toast.achievement("first"); toast.achievement("second");
    for (let i = 0; i < 20; i++) toast.info(`message ${i}`);
    expect(achievements()).toEqual(["first"]);
    expect(useToasts.getState().pendingAchievements).toHaveLength(1);
    expect(useToasts.getState().items.filter((x) => x.kind !== "ach")).toHaveLength(3);
  });
  it("manual dismissal advances exactly once and cancels the old timer", () => {
    toast.achievement("first"); toast.achievement("second");
    const id = useToasts.getState().items[0].id;
    vi.advanceTimersByTime(2000);
    useToasts.getState().dismiss(id);
    useToasts.getState().dismiss(id);
    vi.advanceTimersByTime(2600);
    expect(achievements()).toEqual(["second"]);
    vi.advanceTimersByTime(2000);
    expect(achievements()).toEqual([]);
  });
  it("clear removes pending messages and cancels every timer", () => {
    toast.achievement("first"); toast.achievement("second"); toast.info("info");
    useToasts.getState().clear();
    expect(vi.getTimerCount()).toBe(0);
    vi.runAllTimers();
    expect(useToasts.getState().items).toEqual([]);
    expect(useToasts.getState().pendingAchievements).toEqual([]);
  });
});
