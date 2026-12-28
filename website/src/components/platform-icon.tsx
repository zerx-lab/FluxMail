/** Monochrome system glyphs used on download cards and status rows. */
const glyphs = {
  macos:
    '<rect x="4" y="4.5" width="16" height="11" rx="2"/><path d="M2 19h20M9 19v-1M15 19v-1"/>',
  windows: '<path d="M4 4h7v7H4zM13 4h7v7h-7zM4 13h7v7H4zM13 13h7v7h-7z"/>',
  linux:
    '<rect x="3" y="4" width="18" height="16" rx="2"/><path d="m7 9 3 3-3 3M13 15h4"/>',
  mobile: '<rect x="7" y="2.5" width="10" height="19" rx="2.5"/><path d="M11 18.5h2"/>',
} as const;

export type PlatformGlyphName = keyof typeof glyphs;

export function PlatformIcon({
  name,
  size = 20,
  className = "",
}: {
  name: PlatformGlyphName;
  size?: number;
  className?: string;
}) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.6"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      className={`flex-none ${className}`}
      dangerouslySetInnerHTML={{ __html: glyphs[name] }}
    />
  );
}
