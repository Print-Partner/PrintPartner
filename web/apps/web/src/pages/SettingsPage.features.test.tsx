// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { MemoryRouter } from "react-router-dom";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  TENANT_FEATURE_TOGGLES_CAPABILITY,
  type FeatureSettings,
} from "@print-partner/contracts";
import {
  fetchDiscordNotifySettings,
  saveDiscordNotifySettings,
} from "../api/endpoints/settings";
import SettingsPage from "./SettingsPage";

const state = vi.hoisted((): { capabilities: string[]; featureSettings: FeatureSettings; patchCalls: unknown[]; fetchError: Error | null; patchError: Error | null } => ({
  capabilities: [],
  featureSettings: {
    choices: {},
    effective: {
      farm: { enabled: false, source: "default" },
      orders: { enabled: false, source: "default" },
      bambu: { enabled: false, source: "default" },
      spoolman: { enabled: false, source: "default" },
    },
  },
  patchError: null,
  fetchError: null,
  patchCalls: [],
}));

vi.mock("../hooks/useEngineHealth", () => ({
  useEngineHealth: () => ({
    health: { ok: true, capabilities: state.capabilities },
    error: null,
    loading: false,
    fetching: false,
    refresh: vi.fn(),
  }),
}));

vi.mock("../hooks/useAppUpdateCheck", () => ({
  useAppUpdateCheck: () => ({
    updateCheck: null,
    refresh: vi.fn(),
  }),
}));

vi.mock("../hooks/useJobRunner", () => ({
  useJobRunner: () => ({
    running: false,
    run: vi.fn(),
  }),
}));

vi.mock("../context/AuthContext", () => ({
  useAuth: () => ({
    user: { id: "user-1", email: "user@example.com", display_name: "User", hasPassword: true },
    authRequired: false,
    logout: vi.fn(),
  }),
}));

vi.mock("../context/DateFormatContext", () => ({
  useDateFormat: () => ({
    format: "iso",
    setFormat: vi.fn(),
  }),
}));

vi.mock("../queries/buildTracking", () => ({
  useBuildTrackingSettingsQuery: () => ({
    data: { assembly_tracking: false },
    error: null,
    isLoading: false,
  }),
  useSaveBuildTrackingSettingsMutation: () => ({
    mutate: vi.fn(),
    isPending: false,
  }),
}));

vi.mock("../queries/externalAccess", () => ({
  useExternalAccessSettingsQuery: () => ({
    data: { mode: "off" },
    error: null,
    isLoading: false,
  }),
}));

vi.mock("../api/endpoints/settings", () => ({
  fetchDiscordNotifySettings: vi.fn().mockResolvedValue({
    webhook_url: null,
    notify_on_update: false,
    notify_on_sync: false,
    auto_sync_updates: false,
  }),
  saveDiscordNotifySettings: vi.fn(),
  testDiscordNotify: vi.fn(),
  fetchDateFormatSetting: vi.fn().mockResolvedValue({ format: "iso" }),
  saveDateFormatSetting: vi.fn(),
  fetchBuildTrackingSettings: vi.fn().mockResolvedValue({ assembly_tracking: false }),
  saveBuildTrackingSettings: vi.fn(),
  fetchExternalAccessSettings: vi.fn().mockResolvedValue({ mode: "off" }),
  saveExternalAccessSettings: vi.fn(),
}));

vi.mock("../api/endpoints/filaments", () => ({
  createCustomFilament: vi.fn(),
  deleteCustomFilament: vi.fn(),
  fetchCustomFilaments: vi.fn().mockResolvedValue([]),
}));

vi.mock("../api/endpoints/sourceContent", () => ({
  fetchGitHubPatSettings: vi.fn().mockResolvedValue({ configured: false, token_last_four: null }),
  fetchSourceUpdateCheckSettings: vi.fn().mockResolvedValue({ interval_hours: 24 }),
  saveGitHubPat: vi.fn(),
  saveSourceMonitoringSettings: vi.fn(),
  saveSourceUpdateCheckInterval: vi.fn(),
  startCheckSourceUpdates: vi.fn(),
}));

vi.mock("../components/settings/StlNamingEditor", () => ({
  StlNamingSettingsCard: () => <div data-testid="stl-naming-card" />,
}));
vi.mock("../components/settings/IntegrationsSettingsCard", () => ({
  default: () => <div data-testid="integrations-card" />,
}));
vi.mock("../components/settings/PrintersSettingsCard", () => ({
  default: () => <div data-testid="printers-card" />,
}));
vi.mock("../components/settings/SlicersSettingsCard", () => ({
  default: () => <div data-testid="slicers-card" />,
}));
vi.mock("../components/settings/AboutUpdatesCard", () => ({
  default: () => <div data-testid="about-updates-card" />,
}));
vi.mock("../components/settings/ExternalToolsSettingsCard", () => ({
  default: () => <div data-testid="external-tools-card" />,
}));
vi.mock("../components/settings/BackupManagementCard", () => ({
  default: () => <div data-testid="backup-card" />,
}));
vi.mock("../components/settings/ApiKeyManagementCard", () => ({
  default: () => <div data-testid="api-key-card" />,
}));
vi.mock("../components/settings/LoggingManagementCard", () => ({
  default: () => <div data-testid="logging-card" />,
}));
vi.mock("../components/sources/SourceCategoryManager", () => ({
  default: () => <div data-testid="category-manager" />,
}));
vi.mock("../components/ThemePreferenceControl", () => ({
  default: () => <div data-testid="theme-control" />,
}));

vi.mock("../api/endpoints/tenantFeatures", () => ({
  fetchTenantFeatures: vi.fn().mockImplementation(async () => {
    if (state.fetchError) throw state.fetchError;
    return state.featureSettings;
  }),
  patchTenantFeatures: vi.fn().mockImplementation(async (patch) => {
    state.patchCalls.push(patch);
    if (state.patchError) throw state.patchError;
    const nextChoices = { ...state.featureSettings.choices, ...patch };
    state.featureSettings = {
      choices: nextChoices,
      effective: {
        farm: { enabled: nextChoices.farm ?? false, source: nextChoices.farm ? "user" : "default" },
        orders: { enabled: nextChoices.orders ?? false, source: nextChoices.orders ? "user" : "default" },
        bambu: { enabled: nextChoices.bambu ?? false, source: nextChoices.bambu ? "user" : "default" },
        spoolman: { enabled: nextChoices.spoolman ?? false, source: nextChoices.spoolman ? "user" : "default" },
      },
    };
    return state.featureSettings;
  }),
}));

function renderSettingsPage() {
  const queryClient = new QueryClient({
    defaultOptions: {
      queries: { retry: false },
    },
  });
  return render(
    <QueryClientProvider client={queryClient}>
      <MemoryRouter>
        <SettingsPage />
      </MemoryRouter>
    </QueryClientProvider>,
  );
}

describe("SettingsPage tenant feature toggles gate and controls", () => {
  beforeEach(() => {
    state.capabilities = [];
    state.patchError = null;
    state.fetchError = null;
    state.patchCalls = [];
    state.featureSettings = {
      choices: {},
      effective: {
        farm: { enabled: false, source: "default" },
        orders: { enabled: false, source: "default" },
        bambu: { enabled: false, source: "default" },
        spoolman: { enabled: false, source: "default" },
      },
    };
  });

  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  it("omits feature toggles controls when TENANT_FEATURE_TOGGLES_CAPABILITY is absent", () => {
    state.capabilities = [];
    renderSettingsPage();

    expect(screen.queryByText("Feature toggles")).toBeNull();
    expect(screen.queryByLabelText(/Print farm/i)).toBeNull();
    expect(screen.queryByLabelText(/Orders/i)).toBeNull();
    expect(screen.queryByLabelText(/Bambu printers/i)).toBeNull();
    expect(screen.queryByLabelText(/Spoolman/i)).toBeNull();
  });

  it("renders feature toggles controls with defaults off when capability is present", async () => {
    state.capabilities = [TENANT_FEATURE_TOGGLES_CAPABILITY];
    renderSettingsPage();

    expect(await screen.findByText("Feature toggles")).toBeTruthy();
    const farmSwitch = screen.getByLabelText(/Print farm/i);
    const ordersSwitch = screen.getByLabelText(/Orders/i);
    const bambuSwitch = screen.getByLabelText(/Bambu printers/i);
    const spoolmanSwitch = screen.getByLabelText(/Spoolman/i);

    expect(farmSwitch.getAttribute("aria-checked")).toBe("false");
    expect(ordersSwitch.getAttribute("aria-checked")).toBe("false");
    expect(bambuSwitch.getAttribute("aria-checked")).toBe("false");
    expect(spoolmanSwitch.getAttribute("aria-checked")).toBe("false");
  });

  it("handles functional PATCH toggling and displays saved state", async () => {
    state.capabilities = [TENANT_FEATURE_TOGGLES_CAPABILITY];
    renderSettingsPage();

    const farmSwitch = await screen.findByLabelText(/Print farm/i);
    expect(farmSwitch.getAttribute("aria-checked")).toBe("false");

    fireEvent.click(farmSwitch);

    await waitFor(() => {
      expect(state.patchCalls).toContainEqual({ farm: true });
      expect(farmSwitch.getAttribute("aria-checked")).toBe("true");
    });
  });

  it("displays load error when fetch fails", async () => {
    state.capabilities = [TENANT_FEATURE_TOGGLES_CAPABILITY];
    state.fetchError = new Error("Failed to load features");
    renderSettingsPage();

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Could not load feature toggles: Failed to load features");
  });

  it("displays save error when patch mutation rejects", async () => {
    state.capabilities = [TENANT_FEATURE_TOGGLES_CAPABILITY];
    renderSettingsPage();

    const farmSwitch = await screen.findByLabelText(/Print farm/i);
    state.patchError = new Error("Network error during save");

    fireEvent.click(farmSwitch);

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Failed to save feature toggle: Network error during save");
  });
});

describe("SettingsPage Discord webhook replacement", () => {
  const savedHook = "https://discord.com/[REDACTED]";
  const replacement = "https://discord.com/api/webhooks/123/obviously-fake-replacement";
  const settings = (webhookUrl: string | null) => ({
    webhook_url: webhookUrl,
    notify_on_update: true,
    notify_on_sync: false,
    auto_sync_updates: true,
  });

  beforeEach(() => {
    state.capabilities = [];
    vi.mocked(fetchDiscordNotifySettings).mockResolvedValue(settings(savedHook));
    vi.mocked(saveDiscordNotifySettings).mockImplementation(async (patch) =>
      settings(patch.webhook_url === undefined ? savedHook : (patch.webhook_url ?? null)),
    );
  });

  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
    vi.mocked(fetchDiscordNotifySettings).mockResolvedValue(settings(null));
  });

  async function savedWebhook() {
    const saved = await screen.findByLabelText("Saved webhook URL");
    return { saved, controls: within(saved.parentElement as HTMLElement) };
  }

  function replaceForm() {
    const input = screen.getByPlaceholderText("https://discord.com/api/webhooks/...") as HTMLInputElement;
    const content = within(input.closest("label")?.parentElement as HTMLElement);
    return {
      input,
      save: content.getByRole("button", { name: "Save" }) as HTMLButtonElement,
      cancel: content.getByRole("button", { name: "Cancel" }),
    };
  }

  it("shows the saved webhook as read-only text, not a pre-filled input", async () => {
    renderSettingsPage();
    const { saved, controls } = await savedWebhook();
    expect(saved.tagName).not.toBe("INPUT");
    expect(saved.textContent).toBe(savedHook);
    expect(screen.queryByDisplayValue(savedHook)).toBeNull();
    expect(screen.queryByPlaceholderText("https://discord.com/api/webhooks/...")).toBeNull();
    expect(controls.getByRole("button", { name: "Replace" })).toBeTruthy();
    expect(controls.getByRole("button", { name: "Remove" })).toBeTruthy();
  });

  it("opens Replace with an empty input and a disabled Save that never clears the webhook", async () => {
    renderSettingsPage();
    const { controls } = await savedWebhook();
    fireEvent.click(controls.getByRole("button", { name: "Replace" }));

    const { input, save } = replaceForm();
    expect(input.value).toBe("");
    expect(save.disabled).toBe(true);
    fireEvent.click(save);
    fireEvent.change(input, { target: { value: "   " } });
    expect(save.disabled).toBe(true);
    fireEvent.click(save);

    await Promise.resolve();
    expect(saveDiscordNotifySettings).not.toHaveBeenCalled();
    expect(saveDiscordNotifySettings).not.toHaveBeenCalledWith({ webhook_url: null });
  });

  it("saves a valid replacement and returns to the read-only view", async () => {
    renderSettingsPage();
    const { controls } = await savedWebhook();
    fireEvent.click(controls.getByRole("button", { name: "Replace" }));

    const { input, save } = replaceForm();
    fireEvent.change(input, { target: { value: `  ${replacement}  ` } });
    expect(save.disabled).toBe(false);
    fireEvent.click(save);

    await waitFor(() => {
      expect(saveDiscordNotifySettings).toHaveBeenCalledWith({ webhook_url: replacement });
    });
    expect(saveDiscordNotifySettings).toHaveBeenCalledTimes(1);
    expect((await screen.findByLabelText("Saved webhook URL")).textContent).toBe(replacement);
    expect(screen.queryByPlaceholderText("https://discord.com/api/webhooks/...")).toBeNull();
  });

  it("cancels Replace without saving and keeps the stored webhook", async () => {
    renderSettingsPage();
    const { controls } = await savedWebhook();
    fireEvent.click(controls.getByRole("button", { name: "Replace" }));

    const { input, cancel } = replaceForm();
    fireEvent.change(input, { target: { value: replacement } });
    fireEvent.click(cancel);

    expect((await screen.findByLabelText("Saved webhook URL")).textContent).toBe(savedHook);
    expect(screen.queryByPlaceholderText("https://discord.com/api/webhooks/...")).toBeNull();
    expect(saveDiscordNotifySettings).not.toHaveBeenCalled();
  });

  it("clears the webhook only through the explicit Remove button", async () => {
    renderSettingsPage();
    const { controls } = await savedWebhook();
    fireEvent.click(controls.getByRole("button", { name: "Remove" }));

    await waitFor(() => {
      expect(saveDiscordNotifySettings).toHaveBeenCalledWith({ webhook_url: null });
    });
    expect(saveDiscordNotifySettings).toHaveBeenCalledTimes(1);
    expect(await screen.findByPlaceholderText("https://discord.com/api/webhooks/...")).toBeTruthy();
    expect(screen.queryByLabelText("Saved webhook URL")).toBeNull();
  });
});
