<?php // __callStatic, undefined members, visibility, trait ownership.
class F{ static function __callStatic($n,$a){ return "$n:".implode(',',$a); } function __call($n,$a){ return "i-$n:".count($a); } private function priv(){} private static function sp(){return 'sp';} }
echo F::make(1,2),' ',(new F)->x(1),' ',(new F)->priv(),' ',F::sp(3),"\n"; echo call_user_func(['F','zz'],1),call_user_func('F::yy',2),"\n";
class N{ private function p(){} private static function s(){} protected function q(){} }
foreach([fn()=>(new N)->p(),fn()=>N::s(),fn()=>(new N)->q(),fn()=>(new N)->nope(),fn()=>N::nope(),fn()=>nofn(),fn()=>new Nope,fn()=>Nope::x(),fn()=>N::NOPE,fn()=>N::$nope,fn()=>Nope::X,fn()=>Nope::$x] as $f){ try{ $f(); echo "BAD\n"; }catch(Error $e){ echo get_class($e),':',$e->getMessage(),"\n"; } }
class P{ private const C=1; const D=2; private static $s=1; static function in(){return self::C.self::$s;} } echo P::in(),P::D;
try{P::C;}catch(Error $e){echo $e->getMessage(),"\n";} try{P::$s;}catch(Error $e){echo $e->getMessage(),"\n";} try{P::$zz=1;}catch(Error $e){echo $e->getMessage(),"\n";}
echo P::$nope ?? 'dflt', isset(P::$nope)?'y':'n', isset(P::$s)?'y':'n',"\n"; try{ echo P::NOPE ?? 'd'; }catch(Error $e){echo $e->getMessage(),"\n";}
trait T{ private $sec='s'; protected static $cnt=0; private function hid(){return $this->sec;} public function show(){ self::$cnt++; return $this->hid().self::$cnt; } abstract function nm(); }
class U{ use T; function nm(){return $this->sec;} } class V{ use T; function nm(){return 'v';} } echo (new U)->show(),(new U)->show(),(new V)->show(),(new U)->nm(),"\n";
class S{function __toString(){return 'str';}} echo new S,' ',"a".new S,' ',(string)new S,"\n"; try{ echo new N; }catch(Error $e){echo $e->getMessage(),"\n";}
