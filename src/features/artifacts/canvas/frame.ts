/**
 * The canvas frame's attributes. The sandbox is exactly `allow-scripts`: never same-origin,
 * popups, top navigation or forms. The isolation harness (`src/features/isolation-harness`)
 * builds its frames from these same values, so a run tests the frame that ships.
 */
export const CANVAS_FRAME = { sandbox: "allow-scripts", referrerpolicy: "no-referrer" } as const;
