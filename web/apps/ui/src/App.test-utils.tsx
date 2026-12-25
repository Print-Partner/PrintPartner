import { render } from "@testing-library/react";
import { createMemoryRouter } from "react-router";
import { App, createQueryClient } from "./App";
import { routes } from "./routes";

type Retries = {
  queries: { retry: false; retryDelay?: 0 } | { retryDelay: 0 };
  mutations?: { retryDelay: 0 };
};

export function mountApp(entry: string, retries?: Retries) {
  const router = createMemoryRouter(routes, { initialEntries: [entry] });
  const queryClient = createQueryClient();
  if (retries) {
    const { queries, mutations } = queryClient.getDefaultOptions();
    // Tests that set only queries also clear the mutation defaults.
    queryClient.setDefaultOptions({
      queries: { ...queries, ...retries.queries },
      ...(retries.mutations && { mutations: { ...mutations, ...retries.mutations } }),
    });
  }
  render(<App router={router} queryClient={queryClient} />);
  return { router, queryClient };
}
