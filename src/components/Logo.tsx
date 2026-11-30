/** Sentravue mark: a lens on a navy tile with a status dot. */
export function Logo({ size = 28 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 64 64" role="img" aria-label="Sentravue">
      <rect width="64" height="64" rx="14" fill="#0e2548" />
      <circle cx="32" cy="33" r="20.5" fill="#e2e9f4" />
      <circle cx="32" cy="33" r="17.8" fill="#0c1c3a" />
      <circle cx="32" cy="33" r="12.8" fill="#2563be" />
      <circle cx="32" cy="33" r="4.9" fill="#060e1e" />
      <circle cx="28.2" cy="28.9" r="2.1" fill="#ebf2fc" />
      <circle cx="50" cy="14" r="3.3" fill="#34c778" />
    </svg>
  );
}
