/** True for people who ask their device for less motion. Movement started from code must check it. */
export const still = () => matchMedia("(prefers-reduced-motion: reduce)").matches;
