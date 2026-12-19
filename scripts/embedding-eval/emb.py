"""Mirror of brok's Rust embedding pipelines (nomic + qwen3) in Python, for evaluation."""
import sys, time, numpy as np, onnxruntime as ort
from tokenizers import Tokenizer
MAX=512
class Model:
    def __init__(self, kind, d):
        self.kind=kind
        so=ort.SessionOptions(); so.intra_op_num_threads=4
        so.graph_optimization_level=ort.GraphOptimizationLevel.ORT_ENABLE_ALL
        f = d+('/model_int8.onnx' if kind=='qwen3' else '/model_quantized.onnx')
        self.s=ort.InferenceSession(f, so, providers=['CPUExecutionProvider'])
        self.t=Tokenizer.from_file(d+'/tokenizer.json')
        if kind=='qwen3': self.t.enable_padding(pad_id=151643,pad_token='<|endoftext|>')
        else: self.t.enable_padding()
        self.t.enable_truncation(MAX)
        self.inputs=[i.name for i in self.s.get_inputs()]
    def fmt(self, text, q):
        if self.kind=='qwen3':
            return f"Instruct: Given a code search query, retrieve relevant code snippets or documentation\nQuery:{text}" if q else text
        return ("search_query: " if q else "search_document: ")+text
    def embed(self, texts, q=False, bs=1):
        out=[]
        for i in range(0,len(texts),bs):
            enc=self.t.encode_batch([self.fmt(x,q) for x in texts[i:i+bs]])
            ids=np.array([e.ids for e in enc],dtype=np.int64); m=np.array([e.attention_mask for e in enc],dtype=np.int64)
            b,s=ids.shape; feed={}
            for n in self.inputs:
                if n=='input_ids': feed[n]=ids
                elif n=='attention_mask': feed[n]=m
                elif n=='token_type_ids': feed[n]=np.zeros_like(ids)
                elif n=='position_ids': feed[n]=np.where(m==0,0,np.maximum(np.cumsum(m,1)-1,0))
                elif n.startswith('past_key_values'): feed[n]=np.zeros((b,8,0,128),dtype=np.float32)
                else: raise SystemExit('input '+n)
            h=self.s.run(['last_hidden_state'] if self.kind=='qwen3' else None, feed)[0]
            for r in range(b):
                if self.kind=='qwen3':
                    last=np.nonzero(m[r])[0].max(); v=h[r,last,:768]
                else:
                    mk=m[r][:,None]; v=(h[r]*mk).sum(0)/max(mk.sum(),1)
                    v=(v-v.mean())/np.sqrt(v.var()+1e-5); v=v[:768]
                out.append(v/max(np.linalg.norm(v),1e-12))
        return np.array(out)
