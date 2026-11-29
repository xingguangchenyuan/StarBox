import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Game } from "@/types";

const mocked = vi.hoisted(() => ({
  stop: vi.fn(),
  deleteGame: vi.fn(),
  listGames: vi.fn(),
  listTags: vi.fn(),
  warn: vi.fn(),
}));

vi.mock("@/lib/api", () => ({
  isDemo: false,
  api: {
    stop: mocked.stop,
    deleteGame: mocked.deleteGame,
    listGames: mocked.listGames,
    listTags: mocked.listTags,
  },
}));
vi.mock("@/stores/toasts", () => ({ toast: { warn: mocked.warn, info: vi.fn(), achievement: vi.fn() } }));

import { useApp } from "@/stores/app";

const game = { id: "game-1", title: "Test game", running: true, sessionSec: 30 } as unknown as Game;

describe("removeGame", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useApp.setState({ games: [game], tags: [], sessions: { "game-1": { pid: 123, startedAt: new Date().toISOString() } }, selectedId: "game-1" });
  });

  it("keeps the library record when the process is still running", async () => {
    mocked.stop.mockResolvedValue(false);
    mocked.listGames.mockResolvedValue([game]);
    mocked.listTags.mockResolvedValue([]);

    await useApp.getState().removeGame("game-1");

    expect(mocked.deleteGame).not.toHaveBeenCalled();
    expect(useApp.getState().games).toHaveLength(1);
    expect(mocked.warn).toHaveBeenCalled();
  });

  it("does not delete when the stop command fails", async () => {
    mocked.stop.mockRejectedValue(new Error("access denied"));

    await useApp.getState().removeGame("game-1");

    expect(mocked.deleteGame).not.toHaveBeenCalled();
    expect(useApp.getState().games).toHaveLength(1);
    expect(mocked.warn).toHaveBeenCalled();
  });

  it("deletes after the game has stopped", async () => {
    mocked.stop.mockResolvedValue(true);
    mocked.deleteGame.mockResolvedValue(undefined);
    mocked.listGames.mockResolvedValue([]);
    mocked.listTags.mockResolvedValue([]);

    await useApp.getState().removeGame("game-1");

    expect(mocked.deleteGame).toHaveBeenCalledWith("game-1");
    expect(useApp.getState().games).toEqual([]);
    expect(useApp.getState().selectedId).toBeNull();
  });

  it("continues removal if the process exited before the status refresh", async () => {
    mocked.stop.mockResolvedValue(false);
    mocked.listGames.mockResolvedValue([{ ...game, running: false, sessionSec: 0 }]);
    mocked.listTags.mockResolvedValue([]);
    mocked.deleteGame.mockResolvedValue(undefined);
    mocked.listGames.mockResolvedValueOnce([{ ...game, running: false, sessionSec: 0 }]).mockResolvedValueOnce([]);

    await useApp.getState().removeGame("game-1");

    expect(mocked.deleteGame).toHaveBeenCalledWith("game-1");
    expect(useApp.getState().games).toEqual([]);
  });
});
