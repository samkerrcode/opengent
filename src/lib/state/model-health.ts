// What a run's events say about the health of the model answering it. Pure, so the chat store
// only applies the marks and the rules stay unit-testable.
import type { RunEvent } from "$lib/generated/bindings/RunEvent";
import type { RunPhase } from "$lib/generated/bindings/RunPhase";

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
    switch) and the marks its events imply, from the first output to the run's end. */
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

  /** The mark `event` implies, if any. The first output of a run (text, thinking or a tool call,
      even one still being written)
      marks the answering model healthy once, not per delta. A fallback switch marks the failed
      model offline and follows the fallback from then on. */
  observe(event: RunEvent): HealthMark | null {
    const p = event.payload;
    switch (p.type) {
      case "model_switched": {
        const failed = this.current;
        this.current = { provider_id: p.provider_id, model: p.model };
        this.answered = false;
        return mark(failed, false);
      }
      case "text_delta":
      case "thinking_delta":
      case "tool_call_started":
      case "tool_call":
        if (this.answered) return null;
        this.answered = true;
        return mark(this.current, true);
      default:
        return null;
    }
  }

  /** The mark for the run's terminal `phase`: a failure marks the answering model offline (even
      after output), a completion marks it healthy (also covering a run with no streamed output).
      Cancellation adds no mark; any evidence from streamed output stands. */
  finish(phase: RunPhase): HealthMark | null {
    if (phase === "failed") return mark(this.current, false);
    if (phase === "completed") return mark(this.current, true);
    return null;
  }
}
