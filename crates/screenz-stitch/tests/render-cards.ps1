# Run with Windows PowerShell from the repository root.
$ErrorActionPreference = 'Stop'
$folder = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../../../target/cards'))
[void][IO.Directory]::CreateDirectory($folder)

Add-Type -AssemblyName System.Drawing
Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @'
using System; using System.Drawing; using System.Drawing.Text; using System.Drawing.Imaging; using System.IO; using System.Runtime.InteropServices;
public static class Mk {
 static string[] N={"Anna Keller","Brian Cho","Carla Diaz","David Okoro","Elena Rossi","Farid Aziz","Grace Lin","Hugo Meyer","Ines Costa","Jonas Berg","Kira Novak","Liam Walsh","Mona Singh","Nils Larsen","Olga Petrova","Paul Grant"};
 static string[] Qs={"The onboarding was clear","My manager supports me","I have the tools I need","Meetings are useful","I can focus on my work","Goals are realistic","The office is quiet","Feedback is frequent","I understand our plan","I would recommend us","Training is available","Workload is fair"};
 public static void Run(string kind,int w,int hh,float s,string path){ var b=new Bitmap(w,hh,PixelFormat.Format32bppRgb); var g=Graphics.FromImage(b); g.Clear(Color.White); g.TextRenderingHint=TextRenderingHint.ClearTypeGridFit;
  g.SmoothingMode=System.Drawing.Drawing2D.SmoothingMode.AntiAlias;
  var f=new Font("Segoe UI",13*s,GraphicsUnit.Pixel); var B=new Font("Segoe UI",20*s,FontStyle.Bold,GraphicsUnit.Pixel); var k=Brushes.Black; var gr=new SolidBrush(Color.FromArgb(110,110,110)); var line=new Pen(Color.FromArgb(215,215,215)); var r=new Random(5);
  string[] labels={"Customer","Order date","Ship method","Payment terms","Warehouse","Sales region","Subtotal","Sales tax","Total due","Support contact"};
  string[] opts={"Receive weekly summary","Allow direct messages","Can invite guests","Can export reports","Can edit billing","Two step sign in","Show online status"};
  float y=0; int i=0; Color[] pal={Color.SeaGreen,Color.SteelBlue,Color.IndianRed,Color.DarkOrange,Color.MediumPurple,Color.Teal,Color.Goldenrod};
  while(y<hh){ i++; var c=new SolidBrush(pal[(i*3+i/4)%7]); string n=N[(i*5)%16];
   if(kind=="orders"||kind=="badge"){ g.DrawString("Order "+(kind=="badge"?"summary":(10000+i*37).ToString()),B,k,20*s,y+14*s); g.FillRectangle(c,w-130*s,y+16*s,100*s,26*s); for(int j=0;j<10;j++){ float yy=y+(60+j*28)*s; g.DrawString(labels[j],f,gr,20*s,yy); string v=j==0?n:j==1?("2026-"+(1+i%12)+"-"+(1+i*7%28)):j>=6&&j<9?("$"+(r.Next(10000)/100.0).ToString("0.00")):new[]{"Ground service","Net 30 days","Reno distribution center","Pacific northwest","","","support@example.com"}[Math.Min(6,Math.Max(0,j-2))]; if(kind=="badge") v="standard "+labels[j].ToLower(); g.DrawString(v,f,k,220*s,yy); g.DrawLine(line,20*s,yy+23*s,w-20*s,yy+23*s);} y+=360*s; }
   else if(kind=="members"){ g.FillEllipse(c,20*s,y+14*s,44*s,44*s); g.DrawString(n,B,k,80*s,y+20*s); for(int j=0;j<7;j++){ float yy=y+(76+j*30)*s; g.DrawString(opts[j],f,k,80*s,yy); bool on=r.Next(3)>0; g.FillRectangle(on?Brushes.DodgerBlue:Brushes.LightGray,w-90*s,yy,36*s,18*s); g.FillEllipse(Brushes.White,w-(on?72:88)*s,yy+2*s,14*s,14*s);} g.DrawLine(line,0,y+298*s,w,y+298*s); y+=300*s; }
   else if(kind=="survey"){ g.DrawString(Qs[i%12],B,k,20*s,y+14*s); string[] a={"Strongly disagree","Somewhat disagree","Neither agree nor disagree","Somewhat agree","Strongly agree","Prefer not to answer"}; int sel=r.Next(6); for(int j=0;j<6;j++){ float yy=y+(56+j*30)*s; g.DrawEllipse(Pens.Gray,24*s,yy,16*s,16*s); if(j==sel) g.FillEllipse(Brushes.DodgerBlue,27*s,yy+3*s,10*s,10*s); g.DrawString(a[j],f,k,50*s,yy-2*s);} y+=260*s; }
   else { g.DrawString("Weekly time sheet",B,k,20*s,y+20*s); g.DrawString(n,B,k,300*s,y+20*s); for(int j=0;j<26;j++){ float yy=y+(70+j*32)*s; g.DrawString("Line "+(j+1)+" activity code "+(j*131%97),f,gr,20*s,yy); for(int q=0;q<5;q++) if(r.Next(5)==0) g.DrawString((r.Next(80)/10.0).ToString("0.0"),f,k,(300+q*70)*s,yy); g.DrawLine(line,20*s,yy+26*s,w-20*s,yy+26*s);} y+=960*s; }
  }
  var d=b.LockBits(new Rectangle(0,0,w,hh),ImageLockMode.ReadOnly,PixelFormat.Format32bppRgb); var buf=new byte[w*4*hh]; Marshal.Copy(d.Scan0,buf,0,buf.Length); for(int q=3;q<buf.Length;q+=4) buf[q]=255; File.WriteAllBytes(path,buf); b.UnlockBits(d); g.Dispose(); b.Dispose(); } }
'@

foreach ($kind in 'members','survey','orders','badge','sheet') {
    foreach ($scale in 1.0,1.5,2.0) {
        $name = "doc-$kind-$scale.bin"
        [Mk]::Run($kind, [int](800 * $scale), 11000, $scale, (Join-Path $folder $name))
    }
}
