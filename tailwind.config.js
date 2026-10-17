/** A background token from src/index.css (RGB channels), opacity modifiers included. */
const tok = name => `rgb(var(--rgb-${name}) / <alpha-value>)`;

/** @type {import('tailwindcss').Config} */
export default {
  content: [
    "./index.html",
    "./src/**/*.{js,ts,jsx,tsx}",
  ],
  theme: {
    extend: {
      colors: {
        solid: {
          canvas: tok('solid-canvas'),
          base: tok('solid-base'),
          surface: tok('solid-surface'),
          'surface-elevated': tok('solid-surface-elevated'),
          panel: tok('solid-panel'),
          card: tok('solid-card'),
          element: tok('solid-element'),
          active: tok('solid-active'),
          nested: tok('solid-nested'),
        },
        tint: {
          info: tok('tint-info'),
          'info-hover': tok('tint-info-hover'),
          danger: tok('tint-danger'),
          'danger-hover': tok('tint-danger-hover'),
          success: tok('tint-success'),
          'success-hover': tok('tint-success-hover'),
          warn: tok('tint-warn'),
          violet: tok('tint-violet'),
        },
      },
      animation: {
        'image-change': 'image-fade 0.3s ease-out',
      },
      keyframes: {
        'image-fade': {
          '0%': { opacity: '0.5', transform: 'scale(0.98)' },
          '100%': { opacity: '1', transform: 'scale(1)' },
        },
      },
    },
  },
  plugins: [],
}
