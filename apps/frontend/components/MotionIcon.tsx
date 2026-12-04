import { Icon, type IconName, type IconSize } from "@muteki/ui";

export function MotionIcon({ active, from, to, size = 16, variant }: {
  active: boolean; from: IconName; to: IconName; size?: IconSize; variant?: "theme";
}) {
  return (
    <span className="t-icon-swap" data-state={active ? "b" : "a"} data-variant={variant} aria-hidden="true">
      <span className="t-icon" data-icon="a"><Icon name={from} size={size} /></span>
      <span className="t-icon" data-icon="b"><Icon name={to} size={size} /></span>
    </span>
  );
}
