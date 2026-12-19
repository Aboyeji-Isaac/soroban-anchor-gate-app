import { test, expect } from "@playwright/test";

test.use({ headless: true });

test.describe("Soroban Anchor Gate Web Dashboard", () => {
  test.beforeEach(async ({ page }) => {
    await page.goto("/");
    await expect(page).toHaveTitle(/SorobanAnchor/);
  });

  test.describe("Escrow creation flow", () => {
    test("renders the escrow creation form and wallet connect button", async ({
      page,
    }) => {
      await expect(
        page.getByRole("button", { name: /Connect Freighter/ })
      ).toBeVisible();
      await expect(
        page.getByPlaceholder(/Beneficiary Stellar Public Key/)
      ).toBeVisible();
      await expect(page.getByPlaceholder(/100\.00/)).toBeVisible();
      await expect(
        page.getByPlaceholder(/e\.g\. IBAN:/)
      ).toBeVisible();
    });

    test("fills escrow creation form and reports wallet required on submit", async ({
      page,
    }) => {
      await page
        .getByPlaceholder(/Beneficiary Stellar Public Key/)
        .fill("GAAAAA1111111111111111111111111111111111111111111111111111");
      await page.getByPlaceholder(/100\.00/).fill("100");
      await page.getByPlaceholder(/e\.g\. IBAN:/).fill("IBAN: DE89370400440532013000");
      await page.getByPlaceholder(/7/).fill("7");

      await page.getByRole("button", { name: /Initialize Escrow on Testnet/ }).click();

      await expect(page.getByText(/Status: failed/)).toBeVisible({ timeout: 10000 });
      await expect(
        page.getByText(/Invalid payer wallet address/)
      ).toBeVisible({ timeout: 10000 });
    });

    test("connect wallet button opens the wallet connection flow", async ({
      page,
    }) => {
      await page.getByRole("button", { name: /Connect Freighter/ }).click();
      await expect(
        page.getByText(/Freighter wallet extension not found/)
      ).toBeVisible({ timeout: 10000 });
    });
  });

  test.describe("Filterable dashboard table", () => {
    test("renders all sample escrow rows by default", async ({ page }) => {
      await expect(page.getByRole("heading", { name: /Escrow Dashboard/ })).toBeVisible();
      for (const id of ["E-001", "E-002", "E-003", "E-004", "E-005"]) {
        await expect(page.getByText(id, { exact: true })).toBeVisible();
      }
    });

    test("filters rows by status", async ({ page }) => {
      await page.getByRole("button", { name: "Disbursed" }).click();
      await expect(page.getByText("E-002", { exact: true })).toBeVisible();
      await expect(page.getByText("E-001", { exact: true })).not.toBeVisible();
      await expect(page.getByText("E-003", { exact: true })).not.toBeVisible();
      await expect(page.getByText("E-004", { exact: true })).not.toBeVisible();
      await expect(page.getByText("E-005", { exact: true })).not.toBeVisible();
    });

    test("searches rows by escrow id", async ({ page }) => {
      await page
        .getByPlaceholder(/Escrow ID, recipient, or token\.\.\./)
        .fill("E-003");
      await expect(page.getByText("E-003", { exact: true })).toBeVisible();
      await expect(page.getByText("E-001", { exact: true })).not.toBeVisible();
    });

    test("clears filters and restores all rows", async ({ page }) => {
      await page.getByRole("button", { name: "Disbursed" }).click();
      await expect(page.getByText("E-001", { exact: true })).not.toBeVisible();
      await page.getByRole("button", { name: /Clear/ }).click();
      for (const id of ["E-001", "E-002", "E-003", "E-004", "E-005"]) {
        await expect(page.getByText(id, { exact: true })).toBeVisible();
      }
    });
  });
});

test.describe("Multi-page navigation", () => {
  test("navigates across dashboard, create wizard, and disputes pages", async ({
    page,
  }) => {
    await page.goto("/");
    await page.waitForLoadState("networkidle");
    const primaryNav = page.getByRole("navigation", { name: "Primary" });

    await primaryNav.getByRole("link", { name: "Create Escrow" }).click();
    await expect(page).toHaveURL(/\/create$/, { timeout: 30_000 });
    await expect(
      page.getByRole("heading", { name: "Create Escrow" }),
    ).toBeVisible();

    await primaryNav.getByRole("link", { name: "Disputes" }).click();
    await expect(page).toHaveURL(/\/disputes$/, { timeout: 30_000 });
    await expect(
      page.getByRole("heading", { name: "Arbiter Dispute Resolution" }),
    ).toBeVisible();

    await primaryNav.getByRole("link", { name: "Dashboard" }).click();
    await expect(page).toHaveURL(/\/$/, { timeout: 30_000 });
    await expect(
      page.getByRole("heading", { name: /Soroban Anchor Gate/ }),
    ).toBeVisible();
  });
});

test.describe("/create escrow wizard flow", () => {
  const VALID_RECIPIENT =
    "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF";

  test("validates each step and progresses through all four wizard stages", async ({
    page,
  }) => {
    await page.goto("/create");

    await expect(
      page.getByRole("heading", { name: "Create Escrow" }),
    ).toBeVisible();
    await expect(page.getByTestId("escrow-wizard")).toBeVisible();
    await expect(
      page.getByRole("button", { name: /Connect Freighter/ }),
    ).toBeVisible();

    // Step 1 validation: empty amount blocks progression
    await page
      .getByTestId("escrow-wizard")
      .getByRole("button", { name: "Next" })
      .click();
    await expect(
      page.locator('[role="alert"]:not(#__next-route-announcer__)'),
    ).toBeVisible();

    // Fill valid amount and advance to Step 2
    await page.locator("#wiz-amount").fill("100");
    await page
      .getByTestId("escrow-wizard")
      .getByRole("button", { name: "Next" })
      .click();

    // Step 2 validation: invalid recipient blocks progression
    await page.getByLabel(/Target anchor \/ recipient address/).fill("invalid");
    await page
      .getByTestId("escrow-wizard")
      .getByRole("button", { name: "Next" })
      .click();
    await expect(
      page.locator('[role="alert"]:not(#__next-route-announcer__)'),
    ).toContainText(/valid Stellar public key/);

    // Fill valid recipient and bank routing details, advance to Step 3
    await page
      .getByLabel(/Target anchor \/ recipient address/)
      .fill(VALID_RECIPIENT);
    await page
      .getByLabel(/Recipient bank IBAN \/ routing details/)
      .fill("IBAN: DE89370400440532013000");
    await page
      .getByTestId("escrow-wizard")
      .getByRole("button", { name: "Next" })
      .click();

    // Step 3 validation: out-of-range lock duration blocks progression
    await page.getByLabel(/Timeout \(days\)/).fill("0");
    await page
      .getByTestId("escrow-wizard")
      .getByRole("button", { name: "Next" })
      .click();
    await expect(
      page.locator('[role="alert"]:not(#__next-route-announcer__)'),
    ).toContainText(/whole number of days between 1 and 365/);

    // Set valid lock duration and advance to Step 4 Review & Sign
    await page.getByLabel(/Timeout \(days\)/).fill("7");
    await page
      .getByTestId("escrow-wizard")
      .getByRole("button", { name: "Next" })
      .click();

    await expect(page.getByText("7 days")).toBeVisible();
    await expect(
      page.getByRole("button", { name: "Connect wallet to sign" }),
    ).toBeDisabled();
  });
});

test.describe("/disputes arbiter resolution flow", () => {
  const VALID_ARBITER =
    "GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF";

  test("validates arbiter address, updates split slider, and executes settlement", async ({
    page,
  }) => {
    await page.goto("/disputes");

    await expect(
      page.getByRole("heading", { name: "Arbiter Dispute Resolution" }),
    ).toBeVisible();

    // Submitting without a valid arbiter address triggers validation error
    await page.getByRole("button", { name: /Execute Settlement/ }).click();
    await expect(
      page.locator('[role="alert"]:not(#__next-route-announcer__)'),
    ).toContainText(/valid arbiter Stellar public key/);

    // Adjust dispute slider and verify split display updates
    const slider = page.getByRole("slider", {
      name: /Settlement split percentage for payer/,
    });
    await slider.fill("7500");
    await expect(slider).toHaveAttribute("aria-valuenow", "7500");
    await expect(page.getByText("75.00%").first()).toBeVisible();
    await expect(page.getByText("25.00%").first()).toBeVisible();

    // Enter valid arbiter key and submit settlement
    await page.getByLabel(/Arbiter Stellar Address/).fill(VALID_ARBITER);
    await page.getByRole("button", { name: /Execute Settlement/ }).click();

    await expect(page.getByText(/resolve_dispute_/)).toBeVisible({
      timeout: 10000,
    });

    // Reset restores idle state
    await page.getByRole("button", { name: "Reset" }).click();
    await expect(page.getByText("idle", { exact: true })).toBeVisible();
  });
});

test.describe("/escrow/[id] detail page and timeline", () => {
  test("renders the E-001 sample escrow with its lifecycle timeline", async ({
    page,
  }) => {
    await page.goto("/escrow/E-001");

    await expect(
      page.getByRole("heading", { name: "Escrow E-001" }),
    ).toBeVisible();
    await expect(page.getByText(/Demo · sample data only/)).toBeVisible();

    const timeline = page.getByTestId("escrow-timeline");
    await expect(timeline).toBeVisible();
    await expect(page.getByTestId("escrow-timeline-svg")).toBeVisible();
    await expect(page.getByTestId("relay-status")).toBeVisible();

    for (const stepId of [
      "created",
      "funded",
      "processing",
      "disbursed",
      "completed",
    ]) {
      await expect(page.getByTestId(`timeline-step-${stepId}`)).toBeVisible();
    }

    // Payment QR and receipt only render for on-chain records, so the sample
    // page must not load either lazy chunk.
    await expect(page.getByTestId("payment-qr")).toHaveCount(0);
    await expect(
      page.getByRole("button", { name: /Download PDF receipt/ }),
    ).toHaveCount(0);
  });
});
