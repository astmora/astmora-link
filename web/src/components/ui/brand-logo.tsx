import * as React from 'react';

interface BrandLogoProps {
  size?: number;
  className?: string;
}

/**
 * Astmora / MoraLink 统一品牌图标（Astmora 同源星辰互联：深墨绿曜石底 + 冰白双端互联环 + 翠绿渐白 3D 星轨 + 锐利四角星芒）。
 */
export function BrandLogo({ size = 24, className = '' }: BrandLogoProps) {
  const uid = React.useId().replace(/:/g, '');
  return (
    <svg
      width={size}
      height={size}
      viewBox="18 18 72 72"
      fill="none"
      xmlns="http://www.w3.org/2000/svg"
      className={`shrink-0 ${className}`}
      aria-label="MoraLink"
    >
      <defs>
        <clipPath id={`ml-clip-${uid}`}>
          <rect x="18" y="18" width="72" height="72" rx="16.2" />
        </clipPath>
        <linearGradient id={`ml-bg-${uid}`} gradientUnits="userSpaceOnUse" x1="18" y1="14" x2="90" y2="94">
          <stop offset="0%" stopColor="#182B23" />
          <stop offset="100%" stopColor="#090E0C" />
        </linearGradient>
        <radialGradient id={`ml-glow-${uid}`} gradientUnits="userSpaceOnUse" cx="54" cy="43" r="44">
          <stop offset="0%" stopColor="#3FB584" stopOpacity="0.27" />
          <stop offset="100%" stopColor="#090E0C" stopOpacity="0" />
        </radialGradient>
        <linearGradient id={`ml-pearl-${uid}`} gradientUnits="userSpaceOnUse" x1="36" y1="30" x2="72" y2="78">
          <stop offset="0%" stopColor="#FFFFFF" />
          <stop offset="100%" stopColor="#D4EFE2" />
        </linearGradient>
        <linearGradient id={`ml-orbit-${uid}`} gradientUnits="userSpaceOnUse" x1="30" y1="62" x2="78" y2="46">
          <stop offset="0%" stopColor="#22684B" />
          <stop offset="35%" stopColor="#35B27C" />
          <stop offset="78%" stopColor="#76E9B5" />
          <stop offset="100%" stopColor="#FFFFFF" />
        </linearGradient>
      </defs>
      <g clipPath={`url(#ml-clip-${uid})`}>
        <rect width="108" height="108" fill={`url(#ml-bg-${uid})`} />
        <rect width="108" height="108" fill={`url(#ml-glow-${uid})`} />
        <path d="M 31.50,61.49 L 31.24,60.69 L 31.22,59.83 L 31.44,58.91 L 31.89,57.95 L 32.57,56.95 L 33.48,55.93 L 34.59,54.89 L 35.92,53.85 L 37.42,52.81 L 39.11,51.79 L 40.94,50.80 L 42.92,49.85 L 45.00,48.95 L 47.19,48.10 L 49.44,47.32 L 51.74,46.62 L 54.06,46.00 L 56.39,45.46 L 58.69,45.02 L 60.94,44.68 L 63.11,44.44 L 65.20,44.31 L 67.16,44.28 L 68.99,44.36 L 70.66,44.55 L 72.16,44.84 L 73.47,45.22 L 74.58,45.71 L 75.47,46.29 L 76.14,46.95 L 76.58,47.69 L 76.78,48.50" fill="none" stroke="#22684B" strokeWidth="2.5" strokeLinecap="round" />
        <path d="M 43.04,51.53 L 37.74,56.83 A 9.50,9.50 0 0,0 51.17,70.26 L 56.47,64.96" fill="none" stroke={`url(#ml-pearl-${uid})`} strokeWidth="6.6" strokeLinecap="round" strokeLinejoin="round" />
        <path d="M 51.53,43.04 L 56.83,37.74 A 9.50,9.50 0 0,1 70.26,51.17 L 64.96,56.47" fill="none" stroke={`url(#ml-pearl-${uid})`} strokeWidth="6.6" strokeLinecap="round" strokeLinejoin="round" />
        <path d="M 47.64,60.36 L 60.36,47.64" fill="none" stroke={`url(#ml-pearl-${uid})`} strokeWidth="6.4" strokeLinecap="round" />
        <path d="M 30.37,61.65 L 30.65,62.42 L 31.09,63.14 L 31.68,63.79 L 32.38,64.36 L 33.19,64.87 L 34.09,65.32 L 35.09,65.69 L 36.17,66.01 L 37.34,66.27 L 38.58,66.47 L 39.90,66.62 L 41.28,66.71 L 42.72,66.74 L 44.22,66.71 L 45.76,66.63 L 47.35,66.50 L 48.97,66.31 L 50.61,66.07 L 52.28,65.77 L 53.95,65.43 L 55.63,65.04 L 57.30,64.61 L 58.96,64.13 L 60.59,63.61 L 62.20,63.05 L 63.78,62.45 L 65.31,61.82 L 66.79,61.16 L 68.21,60.47 L 69.57,59.75 L 70.87,59.01 L 72.09,58.25 L 73.23,57.46 L 74.28,56.66 L 75.25,55.84 L 76.12,55.01 L 76.90,54.15 L 77.58,53.27 L 78.15,52.37 L 78.61,51.42 L 78.93,50.44 L 79.09,49.42 L 79.07,48.39 L 78.85,47.38 L 74.53,48.61 L 74.51,48.75 L 74.46,48.92 L 74.38,49.16 L 74.22,49.48 L 73.98,49.88 L 73.63,50.36 L 73.17,50.88 L 72.61,51.45 L 71.93,52.06 L 71.16,52.68 L 70.28,53.32 L 69.31,53.98 L 68.25,54.63 L 67.11,55.28 L 65.90,55.93 L 64.62,56.57 L 63.28,57.19 L 61.88,57.79 L 60.45,58.37 L 58.97,58.93 L 57.46,59.46 L 55.94,59.95 L 54.39,60.41 L 52.85,60.84 L 51.31,61.23 L 49.77,61.57 L 48.26,61.88 L 46.78,62.14 L 45.33,62.36 L 43.93,62.53 L 42.58,62.65 L 41.28,62.73 L 40.06,62.77 L 38.90,62.76 L 37.83,62.70 L 36.84,62.61 L 35.95,62.47 L 35.15,62.30 L 34.46,62.10 L 33.87,61.88 L 33.38,61.64 L 32.99,61.39 L 32.68,61.13 L 32.42,60.85 Z" fill={`url(#ml-orbit-${uid})`} />
        <path d="M 76.69,40.19 Q 76.69,47.99 84.49,47.99 Q 76.69,47.99 76.69,55.79 Q 76.69,47.99 68.89,47.99 Q 76.69,47.99 76.69,40.19 Z" fill="#FFFFFF" />
        <path d="M 36.00,31.00 Q 36.00,35.50 40.50,35.50 Q 36.00,35.50 36.00,40.00 Q 36.00,35.50 31.50,35.50 Q 36.00,35.50 36.00,31.00 Z" fill="#8BF0C2" />
        <path d="M 70.50,69.20 Q 70.50,72.00 73.30,72.00 Q 70.50,72.00 70.50,74.80 Q 70.50,72.00 67.70,72.00 Q 70.50,72.00 70.50,69.20 Z" fill="#5CD6A0" fillOpacity="0.85" />
      </g>
      <rect
        x="18.9"
        y="18.9"
        width="70.2"
        height="70.2"
        rx="15.3"
        stroke="#76E9B5"
        strokeOpacity="0.18"
        strokeWidth="1.8"
      />
    </svg>
  );
}
