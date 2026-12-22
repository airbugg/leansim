package dev.leansim.sample;
import android.app.Activity; import android.graphics.*; import android.os.Bundle; import android.util.LruCache; import android.view.*; import android.widget.*;
/** 20000 rows, each with a generated 160x160 bitmap (32 MB LRU cache) and two text lines. */
public class Main extends Activity {
  final LruCache<Integer,Bitmap> cache=new LruCache<Integer,Bitmap>(32<<20){ protected int sizeOf(Integer k,Bitmap b){return b.getByteCount();} };
  Bitmap make(int n){ Bitmap b=cache.get(n); if(b!=null) return b; b=Bitmap.createBitmap(160,160,Bitmap.Config.ARGB_8888); Canvas c=new Canvas(b); Paint p=new Paint(Paint.ANTI_ALIAS_FLAG);
    p.setShader(new LinearGradient(0,0,160,160,0xff000000|(n*7919),0xff000000|(n*104729),Shader.TileMode.CLAMP)); c.drawRoundRect(0,0,160,160,32,32,p); cache.put(n,b); return b; }
  protected void onCreate(Bundle s){ super.onCreate(s); ListView l=new ListView(this);
    l.setAdapter(new BaseAdapter(){ public int getCount(){return 20000;} public Object getItem(int i){return i;} public long getItemId(int i){return i;}
      public View getView(int i,View v,ViewGroup g){ LinearLayout r=(LinearLayout)v; if(r==null){ r=new LinearLayout(Main.this); r.setPadding(24,24,24,24); r.addView(new ImageView(Main.this),160,160); TextView t=new TextView(Main.this); t.setPadding(24,0,0,0); t.setTextSize(16); r.addView(t);} 
        ((ImageView)r.getChildAt(0)).setImageBitmap(make(i)); ((TextView)r.getChildAt(1)).setText("Row "+i+"\nSome secondary text for item "+i); return r; }});
    setContentView(l); }
}
