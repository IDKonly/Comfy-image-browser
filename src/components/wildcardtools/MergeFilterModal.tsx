import { useState } from "react";
import { Merge } from "lucide-react";
import { splitCommaOrNewline } from "./utils";
import { ModalLayout } from "../ui";

interface MergeFilterModalProps {
  onMerge: (tags: string[]) => void;
  onClose: () => void;
}

/** Small modal to paste comma/newline-separated tags and merge them into a filter list. */
export const MergeFilterModal = ({ onMerge, onClose }: MergeFilterModalProps) => {
  const [input, setInput] = useState("");

  const processMerge = () => {
    const tags = splitCommaOrNewline(input);
    onMerge(tags);
    onClose();
  };

  return (
    // Its own Esc layer (ModalLayout's): without one, Esc here fell through to the Workshop and
    // closed it instead. Pasted text is lost on close, so a stray click outside does not close it.
    <ModalLayout
      onClose={onClose}
      title="Merge Tags"
      icon={<Merge className="w-5 h-5 text-blue-400" />}
      maxWidthClass="max-w-md"
      zClass="z-[70]"
      closeOnBackdrop={false}
    >
        <div className="p-6 space-y-4">
            <p className="text-[10px] text-neutral-300 font-bold uppercase">Paste tags (comma or newline separated)</p>
            <textarea
                value={input}
                onChange={e => setInput(e.target.value)}
                className="w-full h-40 bg-solid-base border border-white/5 rounded-2xl p-4 text-[11px] font-mono focus:outline-none focus:border-blue-500/50 resize-none scrollbar-thin"
                placeholder="tag1, tag2, tag3..."
            />
            <button
                onClick={processMerge}
                className="w-full py-3 bg-blue-600 hover:bg-blue-500 rounded-2xl text-[10px] font-black uppercase tracking-widest text-white transition-all shadow-xl"
            >
                Merge Into List
            </button>
        </div>
    </ModalLayout>
  );
};
