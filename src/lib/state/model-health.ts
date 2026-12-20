// What a run's events say about the health of the model answering it. Pure, so the chat store
// only applies the marks and the rules stay unit-testable.
import type { RunEvent } from "$lib/generated/bindings/RunEvent";

export interface ModelRef {
  provider_id: string;
  model: string;
}

/** One model's new status for the picker's dot. */
export interface HealthMark {
  providerId: string;
  model: string;
  ok: boolean;
}

function mark(m: ModelRef, ok: boolean): HealthMark {
  return { providerId: m.provider_id, model: m.model, ok };
}

/** Follows one run: which model is answering (the selection, or the fallback after an agent's
    switch) and the marks its streamed events imply. The end of the run is not handled here:
    the caller marks `answering` from the run's terminal phase. */
export class RunHealth {
  private current: ModelRef;
  private answered = false;

  constructor(selection: ModelRef) {
    this.current = { provider_id: selection.provider_id, model: selection.model };
  }

  /** The model answering the run now. */
  get answering(): ModelRef {
    return this.current;
  }

  /** Marks implied by `event`, in order to apply. The first output of a run (text, thinking or a
      tool call) marks the answering model healthy once, not per delta. A fallback switch marks the
      failed model offline and follows the fallback from then on. */
  observe(event: RunEvent): HealthMark[] {
    const p = event.payload;
    switch (p.type) {
      case "model_switched": {
        const failed = this.current;
        this.current = { provider_id: p.provider_id, model: p.model };
        this.answered = false;
        return [mark(failed, false)];
      }
      case "text_delta":
      case "thinking_delta":
      case "tool_call":
        if (this.answered) return [];
        this.answered = true;
        return [mark(this.current, true)];
      default:
        return [];
    }
  }
}
