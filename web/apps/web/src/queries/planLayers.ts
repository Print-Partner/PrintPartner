import {
  useMutation,
  useQuery,
  useQueryClient,
  type QueryClient,
} from "@tanstack/react-query";
import {
  addProfileAddonLayer,
  deleteProfileLayer,
  replaceProfileLayer,
  setProfileBaseLayer,
  type ProfileLayer,
} from "../api/endpoints/plans";
import { fetchPlanLayers } from "../api/endpoints/planManifests";
import { queryKeys } from "./keys";
import { invalidatePlanReview } from "./planReview";
import { invalidateProfiles } from "./profiles";
import { invalidatePlanRecipe } from "./planRecipe";

function planLayerMutationScope(profileId: number) {
  return { id: `plan-layers:${profileId}` };
}

async function invalidateLayerDependents(
  queryClient: QueryClient,
  profileId: number,
): Promise<void> {
  await Promise.all([
    invalidatePlanReview(queryClient, profileId),
    invalidateProfiles(queryClient),
    invalidatePlanRecipe(queryClient, profileId),
    queryClient.invalidateQueries({ queryKey: queryKeys.buildWorkflow(profileId) }),
  ]);
}

async function publishPlanLayers(
  queryClient: QueryClient,
  profileId: number,
  layers: ProfileLayer[],
): Promise<void> {
  queryClient.setQueryData(queryKeys.planLayers(profileId), layers);
  await invalidateLayerDependents(queryClient, profileId);
}

export async function invalidatePlanStructure(
  queryClient: QueryClient,
  profileId: number,
): Promise<void> {
  await Promise.all([
    queryClient.invalidateQueries({ queryKey: queryKeys.planLayers(profileId) }),
    invalidateLayerDependents(queryClient, profileId),
  ]);
}

export function usePlanLayersQuery(profileId: number | null, enabled = true) {
  return useQuery({
    queryKey: queryKeys.planLayers(profileId ?? 0),
    queryFn: () => fetchPlanLayers(profileId!),
    enabled: enabled && profileId != null && profileId > 0,
  });
}

export function useSetPlanBaseLayerMutation(profileId: number) {
  const queryClient = useQueryClient();
  return useMutation({
    scope: planLayerMutationScope(profileId),
    mutationFn: (sourceId: number) => {
      const cached = queryClient.getQueryData<ProfileLayer[]>(queryKeys.planLayers(profileId));
      const expected = cached
        ? (cached.find((l) => l.layer_type === "base")?.project_id ?? null)
        : undefined;
      return setProfileBaseLayer(profileId, sourceId, expected);
    },
    onSuccess: (layers) => publishPlanLayers(queryClient, profileId, layers),
  });
}

export function useAddPlanAddonLayerMutation(profileId: number) {
  const queryClient = useQueryClient();
  return useMutation({
    scope: planLayerMutationScope(profileId),
    mutationFn: (sourceId: number) => addProfileAddonLayer(profileId, sourceId),
    onSuccess: (layers) => publishPlanLayers(queryClient, profileId, layers),
  });
}

export function useReplacePlanLayerMutation(profileId: number) {
  const queryClient = useQueryClient();
  return useMutation({
    scope: planLayerMutationScope(profileId),
    mutationFn: ({ layerId, sourceId }: { layerId: number; sourceId: number }) =>
      replaceProfileLayer(profileId, layerId, sourceId),
    onSuccess: (layers) => publishPlanLayers(queryClient, profileId, layers),
  });
}

export function useDeletePlanLayerMutation(profileId: number) {
  const queryClient = useQueryClient();
  return useMutation({
    scope: planLayerMutationScope(profileId),
    mutationFn: (layerId: number) => deleteProfileLayer(profileId, layerId),
    onSuccess: () => invalidatePlanStructure(queryClient, profileId),
  });
}
