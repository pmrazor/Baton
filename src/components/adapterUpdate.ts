import type { AdapterCheck } from "../types";

/** Status line for the result of an adapter version check. */
export function adapterStatusText(check: AdapterCheck): string {
  if (check.latest === null) return "확인하지 못했어요";
  if (check.newer) return `새 버전 ${check.latest}이 있어요`;
  return "최신 버전이에요";
}

/** Message shown after the pin was rewritten. The running app keeps the old pin until restart. */
export const ADAPTER_UPDATED_TEXT = "업데이트했어요. Baton을 다시 시작하면 적용돼요.";
