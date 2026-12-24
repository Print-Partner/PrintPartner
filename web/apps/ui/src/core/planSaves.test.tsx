import { QueryClient, QueryClientProvider, useMutation } from "@tanstack/react-query";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, expect, it } from "vitest";
import { planScope, usePlanSaving } from "./planSaves";

afterEach(cleanup);

it("holds an action until the last queued save of a Plan is done, and for no other change", async () => {
  const answers: (() => void)[] = [];
  const mutationFn = () => new Promise<void>((done) => answers.push(done));
  const client = new QueryClient();
  const wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>{children}</QueryClientProvider>
  );
  const { result } = renderHook(
    () => ({
      off: usePlanSaving("Apply"),
      save: useMutation({ mutationFn, scope: planScope(2) }),
      other: useMutation({ mutationFn }),
    }),
    { wrapper },
  );
  await act(async () => result.current.other.mutate());
  expect(answers).toHaveLength(1);
  expect(result.current.off).toBeNull();
  await act(async () => {
    result.current.save.mutate();
    result.current.save.mutate();
  });
  const saving = "Apply is off until the Plan has saved your last edit.";
  expect(result.current.off).toBe(saving);
  // The first save is answered, and the second, which waited for it, starts.
  await act(async () => answers[1]!());
  await waitFor(() => expect(answers).toHaveLength(3));
  expect(result.current.off).toBe(saving);
  await act(async () => answers[2]!());
  await waitFor(() => expect(result.current.off).toBeNull());
});
