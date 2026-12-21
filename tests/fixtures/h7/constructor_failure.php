<?php // objects whose constructor throws are never destructed.
class C{ public $x; function __construct($f){ $this->x=1; if($f) throw new Exception("ctor"); echo "ok\n"; } function __destruct(){ echo "destroyed\n"; } }
try{ $c=new C(true); }catch(Exception $e){ echo $e->getMessage(),"\n"; }
$c=new C(false); $c=null; echo "z\n";
class B{ function __construct(int $x){} function __destruct(){echo "no\n";} }
try{ new B("abc"); }catch(TypeError $e){ echo $e->getMessage(),"\n"; }
try{ new B(); }catch(ArgumentCountError $e){ echo $e->getMessage(),"\n"; }
class K{ public $i=0; function __clone(){ throw new Exception("cl"); } function __destruct(){echo "kd\n";} }
$k=new K; try{ $z=clone $k; }catch(Exception $e){echo $e->getMessage(),"\n";} echo "end\n";
