import { newIdempotencyKey } from './idempotency.ts'

export interface AgentSubmission {
  conversation: string
  key: string
  text: string
  body: string
}

export class AgentSubmissions {
  private readonly pending = new Map<string, AgentSubmission>()

  get(conversation: string): AgentSubmission | undefined {
    return this.pending.get(conversation)
  }

  begin(conversation: string, text: string, body: string): AgentSubmission {
    const previous = this.get(conversation)
    if (previous?.body === body) return previous
    const submission = { conversation, key: newIdempotencyKey(), text, body }
    this.pending.set(conversation, submission)
    return submission
  }

  settle(submission: AgentSubmission): void {
    if (this.get(submission.conversation) === submission) this.discard(submission.conversation)
  }

  discard(conversation: string): void {
    this.pending.delete(conversation)
  }
}
