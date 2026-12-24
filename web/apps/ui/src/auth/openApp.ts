import { useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "react-router";
import { endRequests } from "../core/client";

/**
 * Opens the app once a password or a code was accepted. A write of the session before can still
 * wait for its retry here, also when no refusal said that it ended, and the new session can be on
 * other data. So this load of the app sends nothing more, and leaving the sign-in screens loads it
 * afresh (`App`).
 */
export function useOpenApp() {
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  return async (address: string) => {
    endRequests(true);
    queryClient.clear();
    await navigate(address, { replace: true });
  };
}
