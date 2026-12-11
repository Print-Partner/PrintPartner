/** Shown for every plate detail the core does not record. */
export const NOT_RECORDED = "Not recorded";

/** "A", "A and B", "A, B and C". */
export const listWords = (words: readonly string[]) =>
  words.length < 2 ? words.join("") : `${words.slice(0, -1).join(", ")} and ${words.at(-1)}`;

export const plural = (n: number, one: string) => `${n} ${n === 1 ? one : `${one}s`}`;
